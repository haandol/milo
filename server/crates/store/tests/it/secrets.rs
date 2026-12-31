use ctx::Ctx;
use domain::Code;
use store::{Credential, atomic};
use storetest::Table;

use crate::support::{assert_refused, store};

#[tokio::test]
async fn a_credential_is_kept_sealed_and_opens_only_for_its_project() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let credential = Credential { token: "secret-sentinel-token".to_owned(), ..Credential::default() };
    let (writer, saved) = (&store, &credential);
    let save = |ctx| async move { writer.save_secret(&ctx, "one", "credential", saved).await };
    atomic(&**writer, &ctx, save).await.unwrap();
    assert!(store.secret(&ctx, "one", "credential").await.unwrap() == credential);
    for (project, id) in [("two", "credential"), ("one", "missing")] {
        assert_refused(store.secret(&ctx, project, id).await, Code::NotReady);
    }
    assert_eq!(store.secret_owner(&ctx, "credential").await.unwrap(), "one");
    assert_refused(store.secret_owner(&ctx, "missing").await, Code::NotReady);
    let text = "value secret-sentinel-token";
    assert_eq!(store.redact(&ctx, "one", text).await.unwrap(), "value [redacted]");
    assert_eq!(store.redact(&ctx, "two", text).await.unwrap(), text);
    let secrets = table.state().await.secrets;
    assert_eq!(secrets.len(), 1);
    assert!(!secrets[0].sealed.is_empty());
    assert!(!format!("{:?}", table.items().await).contains("secret-sentinel"));
}

#[tokio::test]
async fn a_text_is_not_redacted_while_a_credential_of_its_project_cannot_be_read() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let unreadable =
        storetest::Secret { id: "c".to_owned(), project_id: "one".to_owned(), sealed: "AAAA.AAAA.AAAA".to_owned() };
    table.seed(&storetest::State { secrets: vec![unreadable], ..Default::default() }).await;
    assert_refused(store.redact(&ctx, "one", "text").await, Code::NotReady);
    assert_eq!(store.redact(&ctx, "two", "text").await.unwrap(), "text");
}
