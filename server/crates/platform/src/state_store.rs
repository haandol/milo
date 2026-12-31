//! The canonical store as the features see it.

use std::collections::HashMap;

use async_trait::async_trait;
use base::Result;
use cstore::Document;
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Raw};
use store::{AuditEntry, Credential, Kind, Redactor, Store, Transactions};

/// The canonical store every API feature reads and writes: entity documents, the project audit log, sealed credentials
/// with their redaction, and session tokens. [`Store`] says what each operation does; transactions are opened with
/// [`store::atomic`].
///
/// A store that changes only some operations of another one implements [`inner`](Self::inner) and those: what it leaves
/// out is answered by the inner store.
#[async_trait]
pub trait StateStore: Transactions {
    /// The store that answers what this one does not implement.
    fn inner(&self) -> &dyn StateStore;

    async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
        self.inner().get(ctx, kind, id).await
    }

    async fn require(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Raw> {
        self.inner().require(ctx, kind, id).await
    }

    async fn get_many(&self, ctx: &Ctx, kind: Kind, ids: Vec<String>) -> Result<HashMap<String, Raw>> {
        self.inner().get_many(ctx, kind, ids).await
    }

    async fn page(
        &self,
        ctx: &Ctx,
        kind: Kind,
        project: Option<&str>,
        after: &str,
        limit: usize,
    ) -> Result<Vec<Raw>> {
        self.inner().page(ctx, kind, project, after, limit).await
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        self.inner().list(ctx, kind, project).await
    }

    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        self.inner().put(ctx, kind, value, expected).await
    }

    async fn revisions(
        &self,
        ctx: &Ctx,
        kind: Kind,
        id: &str,
        project: &str,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Raw>> {
        self.inner().revisions(ctx, kind, id, project, after, limit).await
    }

    async fn remove_membership(&self, ctx: &Ctx, id: &str) -> Result<()> {
        self.inner().remove_membership(ctx, id).await
    }

    fn audit(&self, ctx: &Ctx, project: &str, actor: &str, action: &str, target: &str, at: i64) -> Result<()> {
        self.inner().audit(ctx, project, actor, action, target, at)
    }

    async fn history(&self, ctx: &Ctx, project: &str, after: i64, limit: usize) -> Result<Vec<AuditEntry>> {
        self.inner().history(ctx, project, after, limit).await
    }

    async fn recent_history(&self, ctx: &Ctx, project: &str, limit: usize) -> Result<Vec<AuditEntry>> {
        self.inner().recent_history(ctx, project, limit).await
    }

    async fn save_secret(&self, ctx: &Ctx, project: &str, id: &str, credential: &Credential) -> Result<()> {
        self.inner().save_secret(ctx, project, id, credential).await
    }

    async fn secret(&self, ctx: &Ctx, project: &str, id: &str) -> Result<Credential> {
        self.inner().secret(ctx, project, id).await
    }

    async fn secret_owner(&self, ctx: &Ctx, id: &str) -> Result<String> {
        self.inner().secret_owner(ctx, id).await
    }

    fn fingerprint(&self, purpose: &str, value: &str) -> String {
        self.inner().fingerprint(purpose, value)
    }

    async fn redactor(&self, ctx: &Ctx, project: &str) -> Result<Redactor> {
        self.inner().redactor(ctx, project).await
    }

    async fn redact(&self, ctx: &Ctx, project: &str, text: &str) -> Result<String> {
        self.inner().redact(ctx, project, text).await
    }

    fn register_sensitive_value(&self, value: &str) {
        self.inner().register_sensitive_value(value);
    }

    async fn add_token(&self, ctx: &Ctx, token: &str, user: &str, expires_at: Option<i64>) -> Result<()> {
        self.inner().add_token(ctx, token, user, expires_at).await
    }

    async fn authenticate(&self, ctx: &Ctx, token: &str, now: i64) -> Result<Option<Raw>> {
        self.inner().authenticate(ctx, token, now).await
    }

    async fn revoke_token(&self, ctx: &Ctx, token: &str) -> Result<()> {
        self.inner().revoke_token(ctx, token).await
    }

    async fn token_exists(&self, ctx: &Ctx, token: &str) -> Result<bool> {
        self.inner().token_exists(ctx, token).await
    }
}

/// The contract value of the record with the id; None when there is none.
pub(crate) async fn stored<T: Document>(ctx: &Ctx, store: &dyn StateStore, id: &str) -> Result<Option<T>> {
    let found = store.get(ctx, Kind::of::<T>(), id).await?;
    Ok(found.map(|found| cstore::decode(&found)).transpose()?)
}

/// The contract value of the record with the id; a missing one is `not_found`.
pub(crate) async fn required<T: Document>(ctx: &Ctx, store: &dyn StateStore, id: &str) -> Result<T> {
    Ok(cstore::decode(&store.require(ctx, Kind::of::<T>(), id).await?)?)
}

/// The JSON object of the record with the id; None when there is none.
pub(crate) async fn stored_object(
    ctx: &Ctx,
    store: &dyn StateStore,
    kind: Kind,
    id: &str,
) -> Result<Option<Object>> {
    let Some(found) = store.get(ctx, kind, id).await? else { return Ok(None) };
    Ok(Some(found.object().ok_or(Code::InternalError)?))
}

/// The canonical store answers every operation itself: each one of the trait must be here.
#[async_trait]
impl StateStore for Store {
    fn inner(&self) -> &dyn StateStore {
        unreachable!("the canonical store implements every operation")
    }

    async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
        Store::get(self, ctx, kind, id).await
    }

    async fn require(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Raw> {
        Store::require(self, ctx, kind, id).await
    }

    async fn get_many(&self, ctx: &Ctx, kind: Kind, ids: Vec<String>) -> Result<HashMap<String, Raw>> {
        Store::get_many(self, ctx, kind, ids).await
    }

    async fn page(
        &self,
        ctx: &Ctx,
        kind: Kind,
        project: Option<&str>,
        after: &str,
        limit: usize,
    ) -> Result<Vec<Raw>> {
        Store::page(self, ctx, kind, project, after, limit).await
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        Store::list(self, ctx, kind, project).await
    }

    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        Store::put(self, ctx, kind, value, expected).await
    }

    async fn revisions(
        &self,
        ctx: &Ctx,
        kind: Kind,
        id: &str,
        project: &str,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Raw>> {
        Store::revisions(self, ctx, kind, id, project, after, limit).await
    }

    async fn remove_membership(&self, ctx: &Ctx, id: &str) -> Result<()> {
        Store::remove_membership(self, ctx, id).await
    }

    fn audit(&self, ctx: &Ctx, project: &str, actor: &str, action: &str, target: &str, at: i64) -> Result<()> {
        Store::audit(self, ctx, project, actor, action, target, at)
    }

    async fn history(&self, ctx: &Ctx, project: &str, after: i64, limit: usize) -> Result<Vec<AuditEntry>> {
        Store::history(self, ctx, project, after, limit).await
    }

    async fn recent_history(&self, ctx: &Ctx, project: &str, limit: usize) -> Result<Vec<AuditEntry>> {
        Store::recent_history(self, ctx, project, limit).await
    }

    async fn save_secret(&self, ctx: &Ctx, project: &str, id: &str, credential: &Credential) -> Result<()> {
        Store::save_secret(self, ctx, project, id, credential).await
    }

    async fn secret(&self, ctx: &Ctx, project: &str, id: &str) -> Result<Credential> {
        Store::secret(self, ctx, project, id).await
    }

    async fn secret_owner(&self, ctx: &Ctx, id: &str) -> Result<String> {
        Store::secret_owner(self, ctx, id).await
    }

    fn fingerprint(&self, purpose: &str, value: &str) -> String {
        Store::fingerprint(self, purpose, value)
    }

    async fn redactor(&self, ctx: &Ctx, project: &str) -> Result<Redactor> {
        Store::redactor(self, ctx, project).await
    }

    async fn redact(&self, ctx: &Ctx, project: &str, text: &str) -> Result<String> {
        Store::redact(self, ctx, project, text).await
    }

    fn register_sensitive_value(&self, value: &str) {
        Store::register_sensitive_value(self, value);
    }

    async fn add_token(&self, ctx: &Ctx, token: &str, user: &str, expires_at: Option<i64>) -> Result<()> {
        Store::add_token(self, ctx, token, user, expires_at).await
    }

    async fn authenticate(&self, ctx: &Ctx, token: &str, now: i64) -> Result<Option<Raw>> {
        Store::authenticate(self, ctx, token, now).await
    }

    async fn revoke_token(&self, ctx: &Ctx, token: &str) -> Result<()> {
        Store::revoke_token(self, ctx, token).await
    }

    async fn token_exists(&self, ctx: &Ctx, token: &str) -> Result<bool> {
        Store::token_exists(self, ctx, token).await
    }
}
