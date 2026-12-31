use ctx::Ctx;
use sha2::{Digest, Sha256};
use store::{Kind, atomic};
use storetest::Table;

use crate::support::{name_of, store, user, with};

#[tokio::test]
async fn a_session_token_authenticates_its_enabled_user_until_it_expires_or_is_revoked() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    // The length limit counts UTF-16 code units: this is 8,194 of them.
    let long = &"😀".repeat(4097);
    let writer = &store;
    atomic(&**writer, &ctx, |ctx| async move {
        writer.put(&ctx, Kind::Users, user("Operator"), 0).await?;
        let disabled = with(&with(&user("off"), "id", "disabled"), "enabled", false);
        writer.put(&ctx, Kind::Users, disabled, 0).await?;
        writer.add_token(&ctx, "session-without-end", "owner", None).await?;
        writer.add_token(&ctx, "session-until-1000", "owner", Some(1000)).await?;
        writer.add_token(&ctx, "disabled-session", "disabled", None).await?;
        writer.add_token(&ctx, "session-of-nobody", "nobody", None).await?;
        writer.add_token(&ctx, long, "owner", None).await
    })
    .await
    .unwrap();
    let tokens = table.state().await.tokens;
    let digest = hex::encode(Sha256::digest("session-without-end"));
    assert_eq!(tokens.len(), 5);
    assert!(tokens.iter().any(|token| token.hash == digest && token.user_id == "owner"));
    assert!(!format!("{:?}", table.items().await).contains("session-without-end"));

    let user = store.authenticate(&ctx, "session-without-end", 1 << 40).await.unwrap();
    assert_eq!(user.as_ref().map(name_of).as_deref(), Some("Operator"));
    assert!(store.authenticate(&ctx, "session-until-1000", 999).await.unwrap().is_some());
    for token in ["session-until-1000", "disabled-session", "session-of-nobody", "unknown-session", "", long] {
        assert!(store.authenticate(&ctx, token, 1000).await.unwrap().is_none(), "{token:.20}");
    }
    assert!(store.token_exists(&ctx, "session-until-1000").await.unwrap(), "an expired token stays recorded");
    store.revoke_token(&ctx, "session-without-end").await.unwrap();
    assert!(!store.token_exists(&ctx, "session-without-end").await.unwrap());
    assert!(store.authenticate(&ctx, "session-without-end", 0).await.unwrap().is_none());
    // A token the store has seen is redacted in every project's texts.
    let redacted = store.redact(&ctx, "any", "Bearer session-until-1000").await.unwrap();
    assert_eq!(redacted, "Bearer [redacted]");
}
