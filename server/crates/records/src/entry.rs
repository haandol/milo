//! Records as the store keeps them.

use std::sync::OnceLock;

use base::Result;
use cstore::Document;
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Raw};
use platform::StateStore;
use store::Kind;

/// A record as the store keeps it.
#[derive(Clone, Debug)]
pub struct Entry<T> {
    /// The contract value, which the rules read.
    pub value: T,
    raw: Raw,
    /// Read when it is first asked for: most readers of a list look at the values alone.
    object: OnceLock<Object>,
}

impl<T: Document> Entry<T> {
    /// Reads a stored body of the type's kind.
    pub fn read(raw: Raw) -> Result<Entry<T>> {
        Ok(Entry { value: cstore::decode(&raw)?, raw, object: OnceLock::new() })
    }
}

impl<T> Entry<T> {
    /// The body as stored.
    pub fn raw(&self) -> &Raw {
        &self.raw
    }

    /// The JSON object in the stored order of its members, which a write starts from.
    pub fn object(&self) -> &Object {
        self.object.get_or_init(|| self.raw.object().expect("a body with a contract value is an object"))
    }
}

/// A stored body as its JSON object, for a caller that needs no contract value; `internal_error` when it is none.
pub fn object(raw: &Raw) -> Result<Object> {
    Ok(raw.object().ok_or(Code::InternalError)?)
}

/// The record with the id; None when there is none.
pub async fn stored<T: Document>(ctx: &Ctx, store: &dyn StateStore, id: &str) -> Result<Option<Entry<T>>> {
    store.get(ctx, Kind::of::<T>(), id).await?.map(Entry::read).transpose()
}

/// The record with the id; a missing one is `not_found`.
pub async fn required<T: Document>(ctx: &Ctx, store: &dyn StateStore, id: &str) -> Result<Entry<T>> {
    Entry::read(store.require(ctx, Kind::of::<T>(), id).await?)
}

/// The project's records, in the store's order; every project's when it is None. One that cannot be read fails the list.
pub async fn listed<T: Document>(
    ctx: &Ctx,
    store: &dyn StateStore,
    project: Option<&str>,
) -> Result<Vec<Entry<T>>> {
    store.list(ctx, Kind::of::<T>(), project).await?.into_iter().map(Entry::read).collect()
}

/// Stores the record as the next revision after `expected`, 0 for a new one, and answers it as stored.
pub async fn put<T: Document>(
    ctx: &Ctx,
    store: &dyn StateStore,
    record: Object,
    expected: f64,
) -> Result<Entry<T>> {
    Entry::read(store.put(ctx, Kind::of::<T>(), record.to_json().into(), expected as i64).await?)
}

/// The JSON object of the record with the id; None when there is none.
pub async fn stored_object(ctx: &Ctx, store: &dyn StateStore, kind: Kind, id: &str) -> Result<Option<Object>> {
    store.get(ctx, kind, id).await?.as_ref().map(object).transpose()
}

/// The JSON objects of the project's records, in the store's order; every project's when it is None.
pub async fn listed_objects(
    ctx: &Ctx,
    store: &dyn StateStore,
    kind: Kind,
    project: Option<&str>,
) -> Result<Vec<Object>> {
    store.list(ctx, kind, project).await?.iter().map(object).collect()
}
