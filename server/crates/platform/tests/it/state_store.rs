use std::sync::Arc;

use apitest::store as canonical;
use base::Result;
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Raw, obj};
use platform::{Dependencies, StateStore};
use store::{Boxed, Credential, Kind, Transactions, atomic};
use storetest::Table;

use crate::support::{code, context};

/// A store that changes nothing of the one below it.
struct Layer(Arc<dyn StateStore>);

impl StateStore for Layer {
    fn inner(&self) -> &dyn StateStore {
        &*self.0
    }
}

impl Transactions for Layer {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.0.atomic_dyn(ctx, operation)
    }
}

fn user(name: &str, revision: i64) -> Object {
    obj! {
        "id" => "user-1", "projectId" => "installation", "revision" => revision, "createdAt" => 1, "updatedAt" => 1,
        "name" => name, "operator" => false, "enabled" => true,
    }
}

fn name(user: &Raw) -> String {
    user.object().unwrap().text("name")
}

/// What a layer leaves out is the canonical store's, the operations without an outcome of their own included.
#[tokio::test]
async fn a_layer_passes_on_what_it_does_not_implement() {
    let Some(table) = Table::create().await else { return };
    let canonical = canonical(&table);
    let store = &*context(Dependencies::new(Arc::new(Layer(canonical.clone())))).store;
    let ctx = Ctx::background();
    let write = async |user: Object, expected: i64| {
        let write = atomic(store, &ctx, |ctx| {
            let raw = Raw::from(user.to_json());
            async move {
                store.audit(&ctx, "installation", "user-1", "user.write", "user-1", 5)?;
                store.put(&ctx, Kind::Users, raw, expected).await
            }
        });
        write.await
    };
    assert_eq!(name(&write(user("Ann", 0), 0).await.unwrap()), "Ann");
    assert_eq!(name(&write(user("Bo", 1), 1).await.unwrap()), "Bo");
    assert_eq!(code(&write(user("Cy", 1), 1).await), Some(Code::Conflict));

    let found = store.get(&ctx, Kind::Users, "user-1").await.unwrap().unwrap();
    assert_eq!(name(&found), "Bo");
    assert_eq!(store.require(&ctx, Kind::Users, "user-1").await.unwrap(), found);
    assert_eq!(code(&store.require(&ctx, Kind::Users, "nobody").await), Some(Code::NotFound));
    let ids = vec!["user-1".to_owned(), "nobody".to_owned()];
    let many = store.get_many(&ctx, Kind::Users, ids).await.unwrap();
    assert_eq!(many.into_iter().collect::<Vec<_>>(), [("user-1".to_owned(), found.clone())]);
    assert_eq!(store.page(&ctx, Kind::Users, None, "", 10).await.unwrap(), std::slice::from_ref(&found));
    assert_eq!(store.page(&ctx, Kind::Users, None, "user-1", 10).await.unwrap(), Vec::<Raw>::new());
    assert_eq!(store.list(&ctx, Kind::Users, None).await.unwrap(), [found]);
    let revisions = store.revisions(&ctx, Kind::Users, "user-1", "installation", 0, 10).await.unwrap();
    assert_eq!(revisions.iter().map(name).collect::<Vec<_>>(), ["Ann", "Bo"]);
    let history = store.history(&ctx, "installation", 0, 10).await.unwrap();
    assert_eq!(history.len(), 2, "the refused write left no entry");
    assert_eq!(store.recent_history(&ctx, "installation", 1).await.unwrap().len(), 1);

    let member = obj! {
        "id" => platform::membership_id("p-1", "user-1"), "projectId" => "p-1", "revision" => 0, "createdAt" => 1,
        "updatedAt" => 1, "userId" => "user-1", "role" => "viewer",
    };
    let (id, member) = (member.text("id"), Raw::from(member.to_json()));
    let written = atomic(store, &ctx, |ctx| {
        let member = member.clone();
        async move { store.put(&ctx, Kind::Memberships, member, 0).await }
    });
    written.await.unwrap();
    let id = id.as_str();
    atomic(store, &ctx, |ctx| async move { store.remove_membership(&ctx, id).await }).await.unwrap();
    assert_eq!(store.get(&ctx, Kind::Memberships, id).await.unwrap(), None);

    let credential = Credential { token: "sk-live-123".to_owned(), ..Credential::default() };
    atomic(store, &ctx, |ctx| {
        let credential = credential.clone();
        async move { store.save_secret(&ctx, "p-1", "cred-1", &credential).await }
    })
    .await
    .unwrap();
    assert_eq!(store.secret(&ctx, "p-1", "cred-1").await.unwrap().token, "sk-live-123");
    assert!(store.secret(&ctx, "p-2", "cred-1").await.is_err(), "the credential of another project");
    assert_eq!(store.secret_owner(&ctx, "cred-1").await.unwrap(), "p-1");
    assert_eq!(store.redact(&ctx, "p-1", "uses sk-live-123").await.unwrap(), "uses [redacted]");
    assert_eq!(store.redactor(&ctx, "p-1").await.unwrap().redact("uses sk-live-123"), "uses [redacted]");
    store.register_sensitive_value("installation-key");
    assert_eq!(store.redact(&ctx, "p-1", "the installation-key").await.unwrap(), "the [redacted]");
    assert_eq!(store.fingerprint("ticket", "a"), canonical.fingerprint("ticket", "a"));

    atomic(store, &ctx, |ctx| async move { store.add_token(&ctx, "session", "user-1", Some(100)).await })
        .await
        .unwrap();
    assert!(store.token_exists(&ctx, "session").await.unwrap());
    assert_eq!(name(&store.authenticate(&ctx, "session", 50).await.unwrap().unwrap()), "Bo");
    assert_eq!(store.authenticate(&ctx, "session", 100).await.unwrap(), None, "the session expired");
    atomic(store, &ctx, |ctx| async move { store.revoke_token(&ctx, "session").await }).await.unwrap();
    assert!(!store.token_exists(&ctx, "session").await.unwrap());
    assert_eq!(store.authenticate(&ctx, "session", 50).await.unwrap(), None, "the session was revoked");
}
