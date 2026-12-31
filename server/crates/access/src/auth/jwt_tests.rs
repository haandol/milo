//! Tokens signed with real keys, against the keys a provider publishes. The time the keys are kept is the runtime's, which
//! the tests hold still.

use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use apitest::{IdentityProvider, Keys, answer, json, segment};
use base::err;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ctx::Ctx;
use domain::Code;
use http::{HeaderValue, Uri};
use jsjson::{Object, Value, arr, obj};

use super::jwt::{Expected, verify};
use super::keys::KeySet;

const ISSUER: &str = "https://provider.example/pool";
const AUDIENCE: &str = "client";
const KEYS_URL: &str = "https://provider.example/pool/.well-known/jwks.json";
const NOW: i64 = 1_800_000_000;

static SIGNING: LazyLock<Keys> = LazyLock::new(|| Keys::new("one"));
static OTHER: LazyLock<Keys> = LazyLock::new(|| Keys::new("one"));

/// A provider that publishes the keys a test sets.
struct Provider {
    provider: IdentityProvider,
    published: Arc<Mutex<Vec<Value>>>,
    keys: KeySet,
}

impl Provider {
    fn new(published: impl IntoIterator<Item = Object>) -> Provider {
        let provider = IdentityProvider::default();
        let published = Arc::new(Mutex::new(published.into_iter().map(Value::from).collect::<Vec<_>>()));
        let keys = published.clone();
        provider.reply(KEYS_URL, move |_| Ok(json(obj! { "keys" => keys.lock().unwrap().clone() })));
        let keys = KeySet::new(Uri::from_static(KEYS_URL), Arc::new(provider.clone()));
        Provider { provider, published, keys }
    }

    fn publish(&self, key: Object) {
        *self.published.lock().unwrap() = vec![key.into()];
    }

    fn reads(&self) -> usize {
        self.provider.requests().len()
    }

    /// Verifies the token half a second after `NOW`.
    async fn verify(&self, token: &str) -> Result<Object, Code> {
        let expected = Expected { issuer: ISSUER, audience: AUDIENCE, now: NOW * 1000 + 500 };
        verify(&Ctx::background(), &self.keys, token, expected).await
    }
}

fn header() -> Object {
    obj! { "alg" => "RS256", "kid" => "one" }
}

fn claims() -> Object {
    obj! { "iss" => ISSUER, "aud" => AUDIENCE, "exp" => NOW + 1, "nbf" => NOW, "iat" => NOW }
}

fn token() -> String {
    SIGNING.sign(&header(), &claims())
}

#[tokio::test(start_paused = true)]
async fn a_token_the_provider_signed_for_the_client_is_answered_as_its_claims() {
    let provider = Provider::new([SIGNING.jwk()]);
    assert_eq!(provider.verify(&token()).await, Ok(claims()));
    let request = &provider.provider.requests()[0];
    assert_eq!((request.method().as_str(), request.uri().to_string().as_str()), ("GET", KEYS_URL));
    assert_eq!(request.headers()["accept"], "application/json, application/jwk-set+json");
}

#[tokio::test(start_paused = true)]
async fn claims_of_another_issuer_client_or_time_are_refused_without_leeway() {
    let provider = Provider::new([SIGNING.jwk()]);
    for (name, value) in [
        ("iss", Value::from("https://provider.example/pool2")),
        ("iss", Value::from("https://provider.example/pool/")),
        ("iss", arr![ISSUER]),
        ("iss", Value::Undefined),
        ("aud", Value::from("client2")),
        // A list is refused also when the client is in it: the pool issues each token to one client.
        ("aud", arr![AUDIENCE]),
        ("aud", arr!["other", AUDIENCE]),
        ("aud", Value::Undefined),
        ("exp", Value::from(NOW)),
        ("exp", Value::from(NOW - 1)),
        ("exp", Value::from((NOW + 1).to_string())),
        ("exp", Value::Null),
        ("exp", Value::Undefined),
        ("nbf", Value::from(NOW + 1)),
        ("nbf", Value::from("0")),
        ("nbf", Value::Null),
        ("iat", Value::from("0")),
        ("iat", Value::Null),
    ] {
        let token = SIGNING.sign(&header(), &claims().with(name, value.clone()));
        assert_eq!(provider.verify(&token).await, Err(Code::Unauthenticated), "{name} {value:?}");
    }
    for name in ["nbf", "iat"] {
        let token = SIGNING.sign(&header(), &claims().with(name, Value::Undefined));
        assert!(provider.verify(&token).await.is_ok(), "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_header_of_another_algorithm_or_with_extensions_nobody_understands_is_refused_before_any_key_is_read() {
    let provider = Provider::new([SIGNING.jwk()]);
    for header in [
        header().with("alg", "none"),
        header().with("alg", "HS256"),
        header().with("alg", "RS512"),
        header().with("alg", "PS256"),
        header().with("alg", "rs256"),
        header().with("alg", arr!["RS256"]),
        header().with("alg", Value::Undefined),
        header().with("crit", arr![]),
        header().with("crit", "b64").with("b64", true),
        header().with("crit", arr!["exp"]).with("b64", true),
        header().with("crit", arr!["b64", "exp"]).with("b64", true),
        header().with("crit", arr!["b64"]),
        header().with("crit", arr!["b64"]).with("b64", "true"),
        header().with("crit", Value::Null),
    ] {
        let token = SIGNING.sign(&header, &claims());
        assert_eq!(provider.verify(&token).await, Err(Code::Unauthenticated), "{header:?}");
    }
    assert_eq!(provider.reads(), 0);
}

#[tokio::test(start_paused = true)]
async fn only_a_payload_in_base64url_is_read() {
    let provider = Provider::new([SIGNING.jwk()]);
    let critical = header().with("crit", arr!["b64"]);
    let encoded = SIGNING.sign(&critical.clone().with("b64", true), &claims());
    assert!(provider.verify(&encoded).await.is_ok());
    let plain = SIGNING.sign(&critical.with("b64", false), &claims());
    assert_eq!(provider.verify(&plain).await, Err(Code::Unauthenticated));
    // An extension that is not called critical is not looked at.
    let ignored = SIGNING.sign(&header().with("b64", false), &claims());
    assert!(provider.verify(&ignored).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_token_that_was_changed_or_is_not_one_is_refused() {
    let provider = Provider::new([SIGNING.jwk()]);
    let signed = token();
    let [head, payload, signature] = signed.split('.').collect::<Vec<_>>()[..] else { panic!("three parts") };
    let forged = segment(&claims().with("sub", "someone else"));
    let list = URL_SAFE_NO_PAD.encode("[]");
    for token in [
        String::new(),
        "..".to_owned(),
        head.to_owned(),
        format!("{head}.{payload}"),
        format!("{head}.{payload}."),
        format!("{signed}."),
        format!("{signed}.{signature}"),
        format!("{head}.{forged}.{signature}"),
        format!("{}.{payload}.{signature}", segment(&header().with("typ", "JWT"))),
        format!("{list}.{payload}.{signature}"),
        // The signature is of the text as it stands: padding and whitespace make it another one.
        format!("{head}.{payload}==.{signature}"),
        format!("{head}.{payload}\n.{signature}"),
        format!("{head}.{payload}.{}", &signature[..signature.len() - 4]),
        format!("{head}.{payload}.{signature}="),
        OTHER.sign(&header(), &claims()),
    ] {
        assert_eq!(provider.verify(&token).await, Err(Code::Unauthenticated), "{token}");
    }
    assert!(provider.verify(&format!("{head}.{payload}.{signature}==")).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_token_is_verified_only_with_the_one_key_that_may_verify_it() {
    let nameless = SIGNING.sign(&obj! { "alg" => "RS256" }, &claims());
    let null_named = SIGNING.sign(&header().with("kid", Value::Null), &claims());
    let key = || SIGNING.jwk();
    for (what, keys, token, holds) in [
        ("the key it names", vec![OTHER.jwk().with("kid", "two"), key()], token(), true),
        ("the only key, for a token without a name", vec![key()], nameless.clone(), true),
        ("the only key, for a token with no name", vec![key()], null_named, true),
        ("the only key of that kind", vec![obj! { "kty" => "EC" }, key()], nameless.clone(), true),
        ("two keys, for a token without a name", vec![OTHER.jwk().with("kid", "two"), key()], nameless, false),
        ("two keys of its name", vec![key(), key()], token(), false),
        ("a key of another name", vec![key().with("kid", "two")], token(), false),
        ("a key without a name", vec![key().with("kid", Value::Undefined)], token(), false),
        ("a name that is no text", vec![key()], SIGNING.sign(&header().with("kid", 1), &claims()), false),
        ("another kind of key", vec![key().with("kty", "EC")], token(), false),
        ("a key of another algorithm", vec![key().with("alg", "RS512")], token(), false),
        ("a key without an algorithm", vec![key().with("alg", Value::Undefined)], token(), true),
        ("a key to encrypt with", vec![key().with("use", "enc")], token(), false),
        ("a key without a use", vec![key().with("use", Value::Undefined)], token(), true),
        ("a key to verify with", vec![key().with("key_ops", arr!["verify"])], token(), true),
        ("a key to sign with", vec![key().with("key_ops", arr!["sign"])], token(), false),
        ("a use stated twice", vec![key().with("key_ops", arr!["verify", "verify"])], token(), false),
        ("uses that are no list", vec![key().with("key_ops", "verify")], token(), false),
        ("a flag that is none", vec![key().with("ext", "true")], token(), false),
        ("a private key", vec![key().with("d", "AQAB")], token(), false),
        ("a key of more primes", vec![key().with("oth", arr![])], token(), false),
        ("a modulus with zeros before it", vec![key().with("n", padded(&key().text("n")))], token(), true),
        ("a short modulus", vec![key().with("n", URL_SAFE_NO_PAD.encode([0xff; 128]))], token(), false),
        ("a modulus of zeros", vec![key().with("n", URL_SAFE_NO_PAD.encode([0; 256]))], token(), false),
        ("no modulus", vec![key().with("n", "")], token(), false),
        ("a modulus with line breaks", vec![key().with("n", key().text("n") + "\r\n")], token(), true),
        ("a modulus with a space", vec![key().with("n", format!(" {}", key().text("n")))], token(), false),
        ("a modulus with a tab", vec![key().with("n", key().text("n") + "\t")], token(), false),
        ("an exponent with a space", vec![key().with("e", "AQ AB")], token(), false),
        ("a modulus that is no text", vec![key().with("n", 1)], token(), false),
        ("an exponent of 1", vec![key().with("e", "AQ")], token(), false),
        ("no exponent", vec![key().with("e", "")], token(), false),
        ("a long exponent", vec![key().with("e", "AAABAAE")], token(), false),
        ("no key", vec![], token(), false),
    ] {
        let verified = Provider::new(keys).verify(&token).await;
        assert_eq!(verified, if holds { Ok(claims()) } else { Err(Code::Unauthenticated) }, "{what}");
    }
}

/// Two keys on either side of the limit, 2^31 - 1, each with a token it signed. One key is refused by its exponent alone.
#[tokio::test(start_paused = true)]
async fn a_key_with_an_exponent_of_more_than_31_bits_verifies_nothing() {
    let recorded = jsjson::parse(include_str!("../../testdata/exponents.json")).unwrap();
    let recorded = recorded.as_array().unwrap();
    for (one, verified) in recorded.iter().zip([Ok(claims()), Err(Code::Unauthenticated)]) {
        let one = one.as_object().unwrap();
        let provider = Provider::new(one.object("key").cloned());
        assert_eq!(provider.verify(&one.text("token")).await, verified, "{:?}", one.number("exponent"));
    }
}

/// The base64url number with two bytes of zeros before it.
fn padded(number: &str) -> String {
    let number = URL_SAFE_NO_PAD.decode(number).unwrap();
    URL_SAFE_NO_PAD.encode([&[0, 0], &number[..]].concat())
}

#[tokio::test(start_paused = true)]
async fn the_keys_are_read_once_for_ten_minutes_however_many_requests_come_together() {
    let provider = Provider::new([SIGNING.jwk()]);
    let token = token();
    let verified = futures::future::join_all((0..8).map(|_| provider.verify(&token))).await;
    assert!(verified.iter().all(Result::is_ok));
    assert_eq!(provider.reads(), 1);
    tokio::time::advance(Duration::from_secs(599)).await;
    assert!(provider.verify(&token).await.is_ok());
    assert_eq!(provider.reads(), 1);

    // The provider withdrew the key.
    provider.publish(OTHER.jwk());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(provider.verify(&token).await, Err(Code::Unauthenticated));
    assert_eq!(provider.reads(), 2);
}

#[tokio::test(start_paused = true)]
async fn an_unknown_key_makes_the_keys_be_read_again_at_most_every_thirty_seconds() {
    let provider = Provider::new([OTHER.jwk().with("kid", "old")]);
    let token = token();
    assert_eq!(provider.verify(&token).await, Err(Code::Unauthenticated));
    provider.publish(SIGNING.jwk());
    tokio::time::advance(Duration::from_secs(29)).await;
    assert_eq!(provider.verify(&token).await, Err(Code::Unauthenticated));
    assert_eq!(provider.reads(), 1);
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(provider.verify(&token).await.is_ok());
    assert_eq!(provider.reads(), 2);
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_is_not_the_keys_is_the_failure_of_the_provider_and_the_next_request_reads_again() {
    let provider = Provider::new([SIGNING.jwk()]);
    let set = obj! { "keys" => arr![SIGNING.jwk()] }.to_json();
    let long = format!("{set}{}", " ".repeat(64 * 1024));
    let replies = [
        (503, "application/json", set.as_str(), Code::ProviderUnavailable),
        (204, "application/json", "", Code::ProviderUnavailable),
        (200, "text/html", &set, Code::ProviderUnavailable),
        (200, "application/jsonp", &set, Code::ProviderUnavailable),
        (200, "", &set, Code::ProviderUnavailable),
        (200, "application/json", "{", Code::ProviderUnavailable),
        (200, "application/json", &long, Code::ProviderUnavailable),
        (200, "application/json", "[]", Code::ProviderUnavailable),
        (200, "application/json", "{}", Code::ProviderUnavailable),
        (200, "application/json", r#"{"keys":{}}"#, Code::ProviderUnavailable),
        (200, "application/json", r#"{"keys":[1]}"#, Code::ProviderUnavailable),
    ];
    for (status, content_type, body, code) in replies {
        let body = body.to_owned();
        provider.provider.reply(KEYS_URL, move |_| Ok(answer(status, content_type, body.clone())));
        assert_eq!(provider.verify(&token()).await, Err(code), "{status} {content_type}");
    }
    assert_eq!(provider.reads(), replies.len());
    provider.provider.reply(KEYS_URL, move |_| Ok(answer(200, "Application/JSON ; charset=utf-8", set.clone())));
    assert!(provider.verify(&token()).await.is_ok());
}

/// Without keys nothing is known about the token, so it is neither accepted nor called invalid.
#[tokio::test(start_paused = true)]
async fn a_provider_that_cannot_be_reached_is_the_failure_of_the_provider_and_the_next_request_reads_again() {
    let provider = Provider::new([SIGNING.jwk()]);
    let forged = OTHER.sign(&header(), &claims());
    provider.provider.reply(KEYS_URL, |_| Err(httpc::Error::unanswered(err!("sentinel"))));
    assert_eq!(provider.verify(&token()).await, Err(Code::ProviderUnavailable));
    assert_eq!(provider.verify(&forged).await, Err(Code::ProviderUnavailable));
    provider.provider.reply(KEYS_URL, |_| {
        let mut redirect = answer(302, "", "");
        redirect.headers_mut().insert("location", HeaderValue::from_static("https://other.example/keys"));
        Ok(redirect)
    });
    assert_eq!(provider.verify(&token()).await, Err(Code::ProviderUnavailable));
    assert_eq!(provider.reads(), 3);
    let set = obj! { "keys" => arr![SIGNING.jwk()] };
    provider.provider.reply(KEYS_URL, move |_| Ok(json(set.clone())));
    assert_eq!(provider.verify(&token()).await, Ok(claims()));
    assert_eq!(provider.verify(&forged).await, Err(Code::Unauthenticated));
}

/// A key the provider may have withdrawn verifies nothing once it is old, also while the provider cannot be asked.
#[tokio::test(start_paused = true)]
async fn old_keys_verify_nothing_while_the_provider_cannot_be_reached() {
    let provider = Provider::new([SIGNING.jwk()]);
    assert!(provider.verify(&token()).await.is_ok());
    provider.provider.reply(KEYS_URL, |_| Err(httpc::Error::unanswered(err!("sentinel"))));
    tokio::time::advance(Duration::from_secs(599)).await;
    assert!(provider.verify(&token()).await.is_ok());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(provider.verify(&token()).await, Err(Code::ProviderUnavailable));
}

/// A failed read leaves the keys that are known to the tokens they can verify while they are young.
#[tokio::test(start_paused = true)]
async fn a_failed_read_for_an_unknown_key_leaves_the_known_keys() {
    let provider = Provider::new([SIGNING.jwk()]);
    assert!(provider.verify(&token()).await.is_ok());
    provider.provider.reply(KEYS_URL, |_| Ok(answer(500, "", "")));
    tokio::time::advance(Duration::from_secs(30)).await;
    let unknown = SIGNING.sign(&header().with("kid", "two"), &claims());
    assert_eq!(provider.verify(&unknown).await, Err(Code::ProviderUnavailable));
    assert!(provider.verify(&token()).await.is_ok());
    assert_eq!(provider.reads(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_provider_has_fifteen_seconds_to_answer() {
    let keys = KeySet::new(Uri::from_static(KEYS_URL), Arc::new(|_| std::future::pending()));
    let expected = Expected { issuer: ISSUER, audience: AUDIENCE, now: NOW * 1000 };
    let began = tokio::time::Instant::now();
    let verified = verify(&Ctx::background(), &keys, &token(), expected).await;
    assert_eq!(verified, Err(Code::ProviderUnavailable));
    assert_eq!(began.elapsed().as_secs(), 15);
}
