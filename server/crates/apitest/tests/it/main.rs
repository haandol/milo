//! The support that the API's tests rely on.

use std::sync::LazyLock;

use apitest::{IdentityProvider, Keys, answer, json, segment};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use ctx::Ctx;
use http::Request;
use httpc::Client;
use jsjson::{Object, obj};
use ring::rsa::PublicKeyComponents;
use ring::signature::RSA_PKCS1_2048_8192_SHA256;
use store::Kind;
use storetest::Document;

static KEYS: LazyLock<Keys> = LazyLock::new(|| Keys::new("test-key"));

/// Whether the public key signed the token.
fn is_signed_with(jwk: &Object, token: &str) -> bool {
    let decode = |text: &str| URL_SAFE_NO_PAD.decode(text).unwrap();
    let (input, signature) = token.rsplit_once('.').unwrap();
    let key = PublicKeyComponents { n: decode(&jwk.text("n")), e: decode(&jwk.text("e")) };
    key.verify(&RSA_PKCS1_2048_8192_SHA256, input.as_bytes(), &decode(signature)).is_ok()
}

#[test]
fn a_token_is_signed_with_the_key_that_the_provider_publishes() {
    let header = obj! { "alg" => "RS256", "kid" => "test-key" };
    let claims = obj! { "sub" => "운영자" };
    let token = KEYS.sign(&header, &claims);
    assert!(token.starts_with(&format!("{}.{}.", segment(&header), segment(&claims))));
    let jwk = KEYS.jwk();
    assert_eq!((jwk.text("kid"), jwk.text("alg")), ("test-key".to_owned(), "RS256".to_owned()));
    assert!(is_signed_with(&jwk, &token));
    assert!(!is_signed_with(&Keys::new("test-key").jwk(), &token));
}

#[tokio::test]
async fn the_provider_answers_what_it_was_told_and_keeps_what_it_was_asked() {
    let provider = IdentityProvider::default();
    let asked = |url: &str| Request::post(url).body(Bytes::from_static(b"code=1")).unwrap();
    let (token, keys) = ("https://login.example/oauth2/token", "https://login.example/jwks.json");
    provider.reply(token, |request| Ok(answer(400, "", request.body().clone())));
    provider.reply(keys, |_| Ok(json(obj! { "keys" => Vec::<Object>::new() })));

    let refused = provider.send(asked(token)).await.unwrap();
    assert_eq!(refused.status(), 400);
    assert_eq!(refused.into_body().read_all(100).await.unwrap(), "code=1");
    let answered = provider.send(asked(keys)).await.unwrap();
    assert_eq!(answered.headers()["content-type"], "application/json");
    assert_eq!(answered.into_body().read_all(100).await.unwrap(), r#"{"keys":[]}"#);
    assert!(provider.send(asked("https://elsewhere.example/")).await.is_err());
    assert_eq!(provider.requests().len(), 3);
    assert_eq!(provider.requests_to(token).len(), 1);
}

#[tokio::test]
async fn a_recorded_state_is_read_as_it_is_and_an_installations_as_its_contract_knows_it() {
    let Some(table) = storetest::Table::create().await else { return };
    let user = obj! {
        "id" => "admin", "projectId" => "installation", "revision" => 1, "createdAt" => 1, "updatedAt" => 1,
        "name" => "Test operator", "operator" => true, "enabled" => true,
    };
    let later = user.clone().with("ofALaterRelease", 1);
    table.write(&[Document::new("users", "admin", "installation", 1, later.to_json())]).await;
    let ctx = &Ctx::background();
    let recorded = apitest::recorded(&table).get(ctx, Kind::Users, "admin").await.unwrap().unwrap();
    assert_eq!(recorded.object(), Some(later));
    let known = apitest::store(&table).get(ctx, Kind::Users, "admin").await.unwrap().unwrap();
    assert_eq!(known.object(), Some(user));
}

#[test]
fn the_repository_is_where_its_contracts_are() {
    assert!(apitest::repository().join("contracts/http/openapi.yaml").exists());
}
