//! What a test reads and changes in the store of a recorded call.

use cstore::Document;
use jsjson::Object;
use records::{Entry, listed};
use replaytest::World;
use store::{Kind, atomic};

/// Every record of the kind.
pub async fn all<T: Document>(world: &World) -> Vec<Entry<T>> {
    listed(&world.ctx, &*world.store, None).await.expect("the records")
}

/// Stores the record over its own revision, 0 for a new one.
pub async fn save(world: &World, kind: Kind, record: &Object) {
    let store = &*world.store;
    let revision = record.number("revision").expect("a revision") as i64;
    let saved =
        atomic(
            store,
            &world.ctx,
            |ctx| async move { store.put(&ctx, kind, record.to_json().into(), revision).await },
        );
    saved.await.expect("a saved record");
}
