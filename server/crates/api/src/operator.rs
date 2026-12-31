use access::auth::INSTALLATION;
use base::Result;
use ctx::Ctx;
use jsjson::obj;
use platform::random_uuid;
use store::{Kind, Store, atomic};

/// Records the development operator with this token, unless the token is recorded already.
pub(crate) async fn record_operator(ctx: &Ctx, store: &Store, token: &str) -> Result<()> {
    if store.token_exists(ctx, token).await? {
        return Ok(());
    }
    atomic(store, ctx, |ctx| async move {
        // Another process that starts now may have recorded it.
        if store.token_exists(&ctx, token).await? {
            return Ok(());
        }
        let (id, now) = (random_uuid()?, base::system_now());
        let operator = obj! {
            "id" => &id,
            "projectId" => INSTALLATION,
            "revision" => 0,
            "createdAt" => now,
            "updatedAt" => now,
            "name" => "운영자",
            "operator" => true,
            "enabled" => true,
        };
        store.put(&ctx, Kind::Users, operator.to_json().into(), 0).await?;
        store.add_token(&ctx, token, &id, None).await
    })
    .await
}
