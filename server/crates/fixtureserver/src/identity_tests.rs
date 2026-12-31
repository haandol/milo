use std::sync::Arc;

use apitest::Keys;
use base::system_now;
use ctx::Ctx;
use domain::{Code, code_of};
use jsjson::{Object, arr, obj};
use storetest::Table;

use super::identity;

const ISSUER: &str = "https://pool.example.test/one";

/// A token of the installation agent, signed with these keys.
fn agent_token(keys: &Keys) -> String {
    let now = system_now() / 1000;
    let claims = obj! {
        "iss" => ISSUER, "aud" => "agent-client", "sub" => "agent", "token_use" => "id", "iat" => now, "exp" => now + 900,
    };
    keys.sign(&obj! { "alg" => "RS256", "kid" => "k" }, &claims)
}

#[tokio::test]
async fn a_token_counts_when_the_given_key_set_signed_it() {
    let Some(table) = Table::create().await else { return };
    let (ctx, keys) = (Ctx::background(), Keys::new("k"));
    let pool = obj! {
        "issuer" => ISSUER, "clientId" => "browser-client", "domain" => "https://login.example.test",
        "publicUrl" => "https://milo.example.test", "agentClientId" => "agent-client", "agentSubject" => "agent",
        "jwks" => obj! { "keys" => arr![keys.jwk()] },
    };
    let identity = identity(&pool.to_json(), apitest::store(&table), Arc::new(system_now)).unwrap();
    assert!(identity.has_agent());
    let user = identity.agent_user(&ctx, &agent_token(&keys)).await.unwrap();
    assert!(user.bool("enabled").unwrap() && !user.text("id").is_empty());
    let forged = identity.agent_user(&ctx, &agent_token(&Keys::new("k"))).await;
    assert_eq!(code_of(&forged.unwrap_err()), Code::Unauthenticated);
}

#[tokio::test]
async fn a_pool_that_is_none_is_refused() {
    let Some(table) = Table::create().await else { return };
    let store = apitest::store(&table);
    for pool in ["{", "[]", &Object::new().to_json()] {
        assert!(identity(pool, store.clone(), Arc::new(system_now)).is_err(), "{pool}");
    }
}
