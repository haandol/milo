//! The keys the identity provider signs with.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use ctx::Ctx;
use domain::Code;
use http::header::ACCEPT;
use http::{HeaderValue, Request, Uri};
use httpc::Client;
use jsjson::{Object, Value};
use ring::rsa::PublicKeyComponents;
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::encoding::key_number;
use super::provider;

/// How long the keys are used before they are read again.
const MAX_AGE: Duration = Duration::from_secs(10 * 60);
/// How long after they were read a token that names an unknown key does not make them be read again, so forged tokens
/// cannot make the server ask the provider at their pace.
const COOLDOWN: Duration = Duration::from_secs(30);

/// The shortest modulus of a key that is used.
const MIN_KEY_BITS: usize = 2048;
/// The longest public exponent of a key that is used, as it is written and as a number: a signed 32-bit one.
const MAX_EXPONENT_BYTES: usize = 4;
const MAX_EXPONENT_BITS: usize = 31;

pub type PublicKey = PublicKeyComponents<Vec<u8>>;

/// The provider's JSON Web Key Set, read when it is needed and kept for a while.
pub struct KeySet {
    url: Uri,
    client: Arc<dyn Client>,
    known: Mutex<Known>,
}

/// The keys as they were read last.
#[derive(Default)]
struct Known {
    keys: Vec<Object>,
    read: Option<Instant>,
}

impl Known {
    fn is_younger(&self, age: Duration) -> bool {
        self.read.is_some_and(|read| read.elapsed() < age)
    }

    /// The keys that may verify a token naming this key.
    fn usable(&self, kid: &Value) -> Vec<&Object> {
        self.keys.iter().filter(|key| is_usable(key, kid)).collect()
    }
}

impl KeySet {
    pub fn new(url: Uri, client: Arc<dyn Client>) -> KeySet {
        KeySet { url, client, known: Mutex::default() }
    }

    /// The one key a token's `kid` names, or the only one there is for a token that names none. The set is read again
    /// when it is old, and once more for an unknown key.
    ///
    /// It is `unauthenticated` when no single key can verify the token, and `provider_unavailable` when the provider
    /// cannot be reached or answered with something else than its keys: that says nothing about the token, which is not
    /// accepted either.
    pub async fn find(&self, ctx: &Ctx, kid: &Value) -> Result<PublicKey, Code> {
        // Held while the set is read: requests that come together make one request to the provider.
        let mut known = self.known.lock().await;
        if !known.is_younger(MAX_AGE) {
            *known = self.read(ctx).await?;
        }
        if known.usable(kid).is_empty() && !known.is_younger(COOLDOWN) {
            *known = self.read(ctx).await?;
        }
        match known.usable(kid)[..] {
            [key] => public_key(key).ok_or(Code::Unauthenticated),
            _ => Err(Code::Unauthenticated),
        }
    }

    async fn read(&self, ctx: &Ctx) -> Result<Known, Code> {
        let ctx = &ctx.with_timeout(provider::TIME_LIMIT);
        let mut request = Request::new(Bytes::new());
        *request.uri_mut() = self.url.clone();
        let accepted = HeaderValue::from_static("application/json, application/jwk-set+json");
        request.headers_mut().insert(ACCEPT, accepted);
        let answer = provider::send(ctx, &*self.client, request).await.ok_or(Code::ProviderUnavailable)?;
        let set = provider::json(ctx, answer).await?;
        let keys = set.member("keys").as_array().ok_or(Code::ProviderUnavailable)?;
        let keys: Option<Vec<Object>> = keys.iter().map(|key| key.as_object().cloned()).collect();
        Ok(Known { keys: keys.ok_or(Code::ProviderUnavailable)?, read: Some(Instant::now()) })
    }
}

/// Whether the JSON Web Key may verify an RS256 signature of a token naming `kid`, which is nullish when it names none.
fn is_usable(key: &Object, kid: &Value) -> bool {
    let is_or_absent = |name, expected: &str| !key.has(name) || is(key.member(name), expected);
    let named = kid.is_nullish() || kid.as_js().is_some_and(|kid| key.string("kid") == Some(kid));
    let extractable = key.get("ext").is_none_or(|flag| flag.as_bool().is_some());
    let verifies = key.get("key_ops").is_none_or(|operations| operations.as_array().is_some_and(may_verify));
    extractable
        && verifies
        && named
        && is(key.member("kty"), "RSA")
        && is_or_absent("alg", "RS256")
        && is_or_absent("use", "sig")
}

/// Whether the operations of a key are distinct names, `verify` among them.
fn may_verify(operations: &[Value]) -> bool {
    let mut seen = HashSet::new();
    operations.iter().all(|operation| operation.as_js().is_some_and(|name| seen.insert(name.as_bytes())))
        && operations.iter().any(|operation| is(operation, "verify"))
}

fn is(value: &Value, text: &str) -> bool {
    value.as_js().is_some_and(|value| value == text)
}

/// The RSA public key a JSON Web Key holds.
fn public_key(key: &Object) -> Option<PublicKey> {
    // A private key, or one of more than two primes, is not what a provider publishes.
    if key.has("d") || key.has("oth") {
        return None;
    }
    let number = |name| key_number(key.string(name)?.to_str()?);
    let (n, e) = (number("n")?, number("e")?);
    let is_short = e.len() <= MAX_EXPONENT_BYTES;
    let (n, e) = (without_zeros(&n), without_zeros(&e));
    // The verification itself refuses an exponent that is even or less than 3.
    (bits(&n) >= MIN_KEY_BITS && is_short && bits(&e) <= MAX_EXPONENT_BITS).then_some(PublicKey { n, e })
}

/// The length in bits of a number without zeros in front of it.
fn bits(number: &[u8]) -> usize {
    number.first().map_or(0, |first| number.len() * 8 - first.leading_zeros() as usize)
}

/// The number without the zeros in front of it, which the verification takes for a malformed one.
fn without_zeros(number: &[u8]) -> Vec<u8> {
    number.iter().copied().skip_while(|byte| *byte == 0).collect()
}
