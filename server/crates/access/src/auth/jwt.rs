//! Verification of the identity provider's tokens: compact JSON Web Tokens signed with RS256.

use ctx::Ctx;
use domain::Code;
use jsjson::{JsStr, Object, Value};
use ring::signature::RSA_PKCS1_2048_8192_SHA256;

use super::encoding::{base64url, json};
use super::keys::{KeySet, PublicKey};

/// What a token must state besides a signature that verifies.
pub struct Expected<'a> {
    pub issuer: &'a str,
    /// The client the token was issued to.
    pub audience: &'a str,
    /// The current time in milliseconds. Tokens state whole seconds; no leeway is given.
    pub now: i64,
}

/// The claims of a token that a key of the provider signed with RS256, that this issuer issued to this client and that
/// is current: it states when it expires, that is still to come, and the time it holds from, when it states one, is
/// not. What else the claims must be is the caller's to check.
///
/// It fails with `unauthenticated`, or with `provider_unavailable` when the provider's keys cannot be read, so nothing is
/// known about the token.
pub async fn verify(ctx: &Ctx, keys: &KeySet, token: &str, expected: Expected<'_>) -> Result<Object, Code> {
    let token = Token::read(token).ok_or(Code::Unauthenticated)?;
    let key = keys.find(ctx, token.header.member("kid")).await?;
    token.claims(&key).filter(|claims| holds(claims, &expected)).ok_or(Code::Unauthenticated)
}

/// A token whose header may be verified; nothing of it is known to be true yet.
struct Token<'a> {
    header: Object,
    /// The header and the payload as they are signed.
    signed: &'a str,
    payload: &'a str,
    signature: &'a str,
}

impl<'a> Token<'a> {
    fn read(token: &'a str) -> Option<Token<'a>> {
        let (signed, signature) = token.rsplit_once('.')?;
        let (header, payload) = signed.split_once('.')?;
        if payload.contains('.') {
            return None;
        }
        let header = object(header)?;
        let is_read = understands_extensions(&header) && header.string("alg") == Some(JsStr::new("RS256"));
        is_read.then_some(Token { header, signed, payload, signature })
    }

    /// What the token claims, when the key signed it.
    fn claims(&self, key: &PublicKey) -> Option<Object> {
        let signature = base64url(self.signature)?;
        // A payload that is signed as it is, not in base64url, is another kind of token.
        if self.header.has("crit") && self.header.bool("b64") == Some(false) {
            return None;
        }
        key.verify(&RSA_PKCS1_2048_8192_SHA256, self.signed.as_bytes(), &signature).ok()?;
        object(self.payload)
    }
}

/// The object a part of a token encodes.
fn object(part: &str) -> Option<Object> {
    match json(&base64url(part)?)? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

/// Whether the extensions the header calls critical, if any, are only `b64`, and it states that one.
fn understands_extensions(header: &Object) -> bool {
    let is_b64 = |name: &Value| name.as_js().is_some_and(|name| name == "b64");
    header.get("crit").is_none_or(|critical| {
        critical.as_array().is_some_and(|names| !names.is_empty() && names.iter().all(is_b64))
            && header.bool("b64").is_some()
    })
}

fn holds(claims: &Object, expected: &Expected<'_>) -> bool {
    let is = |name, text: &str| claims.string(name).is_some_and(|value| value == text);
    let now = expected.now.div_euclid(1000) as f64;
    // A time the token states but that is no number is NaN, which is on neither side of now.
    let time = |name| claims.get(name).map(|value| value.as_number().unwrap_or(f64::NAN));
    is("iss", expected.issuer)
        && is("aud", expected.audience)
        && time("exp").is_some_and(|expires| expires > now)
        && time("nbf").is_none_or(|from| from <= now)
        && time("iat").is_none_or(|issued| !issued.is_nan())
}
