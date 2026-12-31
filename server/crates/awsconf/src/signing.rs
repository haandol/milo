//! Signature Version 4 for the requests that no client of the SDK sends.

use std::fmt::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_credential_types::Credentials;
use aws_sigv4::http_request::{PayloadChecksumKind, SignableBody, SignableRequest, SigningParams, SigningSettings};
use aws_sigv4::sign::v4;
use base::ResultExt;
use bytes::Bytes;
use http::HeaderValue;

/// Signs a request with the headers it carries, at `at` milliseconds since the epoch: adds the date, the session token of
/// credentials that have one, the hash of a body, and the signature. What is signed is what is sent, so nothing may
/// change the request afterwards, and its query must be written as [`canonical_query`] writes one.
pub fn sign(
    request: &mut http::Request<Bytes>,
    credentials: &Credentials,
    region: &str,
    service: &str,
    at: i64,
) -> base::Result<()> {
    // The token is signed as one of the request's own headers: the signer signs its own copy with the spaces around it,
    // which no server sees.
    if let Some(token) = credentials.session_token() {
        let mut token = HeaderValue::from_str(token).context("a session token that cannot be sent")?;
        token.set_sensitive(true);
        request.headers_mut().insert("x-amz-security-token", token);
    }
    let (id, secret) = (credentials.access_key_id(), credentials.secret_access_key());
    let identity = Credentials::new(id, secret, None, None, "signing").into();
    let mut settings = SigningSettings::default();
    if !request.body().is_empty() {
        settings.payload_checksum_kind = PayloadChecksumKind::XAmzSha256;
    }
    let params = SigningParams::from(
        v4::SigningParams::builder()
            .identity(&identity)
            .region(region)
            .name(service)
            .time(signing_time(at))
            .settings(settings)
            .build()
            .map_err(base::Error::new)?,
    );
    let headers = request
        .headers()
        .iter()
        .map(|(name, value)| Ok((name.as_str(), value.to_str().context("a header that cannot be signed")?)))
        .collect::<base::Result<Vec<_>>>()?;
    let signable = SignableRequest::new(
        request.method().as_str(),
        request.uri().to_string(),
        headers.into_iter(),
        SignableBody::Bytes(request.body()),
    )
    .map_err(base::Error::new)?;
    let (instructions, _) =
        aws_sigv4::http_request::sign(signable, &params).map_err(base::Error::new)?.into_parts();
    instructions.apply_to_request_http1x(request);
    Ok(())
}

/// The time to sign at, from milliseconds since the epoch.
pub fn signing_time(at: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(u64::try_from(at).unwrap_or(0))
}

/// The query string of `parameters` as the service writes it before it checks the signature: every name and value percent
/// encoded but for the unreserved characters of RFC 3986, in the order of their encoded names.
pub fn canonical_query<N, V>(parameters: impl IntoIterator<Item = (N, V)>) -> String
where
    N: AsRef<str>,
    V: AsRef<str>,
{
    let mut encoded: Vec<_> = parameters
        .into_iter()
        .map(|(name, value)| (percent_encode(name.as_ref()), percent_encode(value.as_ref())))
        .collect();
    encoded.sort();
    encoded.iter().map(|(name, value)| format!("{name}={value}")).collect::<Vec<_>>().join("&")
}

fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            // Writing to a string does not fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}
