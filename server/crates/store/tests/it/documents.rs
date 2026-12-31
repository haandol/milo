use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::{Result, err};
use bytes::Bytes;
use ctx::Ctx;
use domain::Code;
use jsjson::Raw;
use sha2::{Digest, Sha256};
use store::{BodyBlob, CanonicalBlobs, INLINE_BODY_BYTES, Kind, Options, PAGE_SIZE, REVISION_PAGE_SIZE, atomic};
use storetest::Table;

use crate::support::{assert_refused, document, fields, ids, opened, options, put, revision_of, store, with};

#[tokio::test]
async fn documents_are_paged_in_the_order_of_their_ids() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let store = &store;
    atomic(&**store, &ctx, |ctx| async move {
        for number in 0..PAGE_SIZE + 5 {
            let project = if number % 2 == 0 { "one" } else { "two" };
            store.put(&ctx, Kind::Runs, document(&format!("run-{number:03}"), project), 0).await?;
        }
        Ok(())
    })
    .await
    .unwrap();
    let page = store.page(&ctx, Kind::Runs, Some("one"), "run-004", 2).await.unwrap();
    assert_eq!(ids(&page), ["run-006", "run-008"]);
    let page = store.page(&ctx, Kind::Runs, None, "run-004", 2).await.unwrap();
    assert_eq!(ids(&page), ["run-005", "run-006"]);
    for limit in [0, PAGE_SIZE + 1] {
        assert_refused(store.page(&ctx, Kind::Runs, None, "", limit).await, Code::InvalidInput);
    }
    let all = ids(&store.list(&ctx, Kind::Runs, None).await.unwrap());
    assert_eq!(all, (0..PAGE_SIZE + 5).map(|number| format!("run-{number:03}")).collect::<Vec<_>>());
    assert_eq!(store.list(&ctx, Kind::Runs, Some("one")).await.unwrap().len(), (PAGE_SIZE + 6) / 2);
    assert!(store.get(&ctx, Kind::Runs, "missing").await.unwrap().is_none());
    assert_refused(store.require(&ctx, Kind::Runs, "missing").await, Code::NotFound);
}

#[tokio::test]
async fn a_body_is_stored_as_given_with_its_revision() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let given = r#"{"id":"r","projectId":"p","title":"<b>& 😀","revision":5,"nested":{"revision":1}}"#;
    let expected = r#"{"id":"r","projectId":"p","title":"<b>& 😀","revision":1,"nested":{"revision":1}}"#;
    let stored = put(&store, &ctx, Kind::Runs, &Raw::new(given), 0).await.unwrap();
    assert_eq!(*stored, *expected.as_bytes());
    let state = table.state().await;
    assert_eq!((&*state.documents[0].body, &*state.revisions[0].body), (expected, expected));
    assert_eq!(store.get(&ctx, Kind::Runs, "r").await.unwrap(), Some(Raw::new(expected)));
    // A document is not changed under another project's id.
    assert_refused(put(&store, &ctx, Kind::Runs, &document("r", "other"), 1).await, Code::Conflict);
    let nameless = put(&store, &ctx, Kind::Runs, &Raw::new(r#"{"id":"r"}"#), 1).await;
    assert_refused(nameless, Code::InvalidInput);
}

#[tokio::test]
async fn the_documents_that_exist_are_found_by_their_ids() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    for (id, project) in [("e1", "p"), ("e2", "q")] {
        put(&store, &ctx, Kind::Runs, &document(id, project), 0).await.unwrap();
    }
    let wanted = ["e2", "missing", "e1", "e2"].map(str::to_owned).to_vec();
    let found = store.get_many(&ctx, Kind::Runs, wanted).await.unwrap();
    let mut projects: Vec<_> = found.iter().map(|(id, body)| (&**id, fields(body).text("projectId"))).collect();
    projects.sort();
    assert_eq!(projects, [("e1", "p".to_owned()), ("e2", "q".to_owned())]);
    assert!(store.get_many(&ctx, Kind::Runs, Vec::new()).await.unwrap().is_empty());
}

#[tokio::test]
async fn documents_of_projects_with_similar_names_stay_apart() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    for (id, project) in [("a", "p"), ("b", "p#x"), ("c", "p-2"), ("x#d", "p")] {
        put(&store, &ctx, Kind::Runs, &document(id, project), 0).await.unwrap();
    }
    for (project, expected) in [("p", vec!["a", "x#d"]), ("p#x", vec!["b"]), ("p-2", vec!["c"]), ("", vec![])] {
        let listed = store.list(&ctx, Kind::Runs, Some(project)).await.unwrap();
        assert_eq!(ids(&listed), expected, "{project}");
    }
    assert_eq!(ids(&store.list(&ctx, Kind::Runs, None).await.unwrap()), ["a", "b", "c", "x#d"]);
    // A key DynamoDB cannot hold is refused before anything is written.
    let long = put(&store, &ctx, Kind::Runs, &document(&"i".repeat(2000), "p"), 0).await;
    assert_refused(long, Code::InvalidInput);
    assert!(store.get(&ctx, Kind::Runs, &"i".repeat(5000)).await.unwrap().is_none());
}

#[tokio::test]
async fn a_membership_created_again_continues_its_revision_history() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    let store = &store;
    let membership = with(&with(&document("membership", "project"), "userId", "member"), "role", "contributor");
    put(store, &ctx, Kind::Memberships, &membership, 0).await.unwrap();
    let remove = |ctx| async move { store.remove_membership(&ctx, "membership").await };
    atomic(&**store, &ctx, remove).await.unwrap();
    assert!(store.get(&ctx, Kind::Memberships, "membership").await.unwrap().is_none());
    // Removing it again changes nothing.
    atomic(&**store, &ctx, remove).await.unwrap();
    let again = put(store, &ctx, Kind::Memberships, &with(&membership, "role", "viewer"), 0).await.unwrap();
    assert_eq!(revision_of(&again), 2);
    let revisions = store.revisions(&ctx, Kind::Memberships, "membership", "project", 0, REVISION_PAGE_SIZE).await;
    let roles: Vec<String> = revisions.unwrap().iter().map(|revision| fields(revision).text("role")).collect();
    assert_eq!(roles, ["contributor", "viewer"]);
    assert_refused(put(store, &ctx, Kind::Memberships, &membership, 0).await, Code::Conflict);
    assert_eq!(store.require(&ctx, Kind::Memberships, "membership").await.unwrap(), again);
}

#[tokio::test]
async fn revisions_are_paged_from_the_oldest_and_only_for_their_project() {
    let Some(table) = Table::create().await else { return };
    let (ctx, store) = (Ctx::background(), store(&table));
    for expected in 0..12 {
        put(&store, &ctx, Kind::Runs, &document("r", "p"), expected).await.unwrap();
    }
    let page = store.revisions(&ctx, Kind::Runs, "r", "p", 8, 3).await.unwrap();
    assert_eq!(page.iter().map(revision_of).collect::<Vec<_>>(), [9, 10, 11]);
    assert!(store.revisions(&ctx, Kind::Runs, "r", "other", 0, 3).await.unwrap().is_empty());
    for (after, limit) in [(-1, 1), (0, 0), (0, PAGE_SIZE + 1)] {
        assert_refused(store.revisions(&ctx, Kind::Runs, "r", "p", after, limit).await, Code::InvalidInput);
    }
}

#[derive(Default)]
struct MemoryBlobs(Mutex<HashMap<String, Bytes>>);

#[async_trait]
impl CanonicalBlobs for MemoryBlobs {
    async fn write(&self, _: &Ctx, body: Bytes) -> Result<BodyBlob> {
        let sha256 = digest(&body);
        let key = format!("canonical/{sha256}.json");
        let bytes = body.len() as u64;
        self.0.lock().unwrap().insert(key.clone(), body);
        Ok(BodyBlob { key, sha256, bytes })
    }

    async fn read(&self, _: &Ctx, reference: &BodyBlob) -> Result<Bytes> {
        self.0.lock().unwrap().get(&reference.key).cloned().ok_or_else(|| err!("no such blob"))
    }
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

#[tokio::test]
async fn a_large_body_is_kept_in_the_canonical_blobs_and_read_back_only_as_it_was_written() {
    let Some(table) = Table::create().await else { return };
    let (ctx, blobs) = (Ctx::background(), Arc::new(MemoryBlobs::default()));
    let store = opened(Options { blobs: Some(blobs.clone()), ..options(&table) });
    let large = with(&document("large", "p"), "text", "x".repeat(INLINE_BODY_BYTES));
    let stored = put(&store, &ctx, Kind::Runs, &large, 0).await.unwrap();
    let digest = digest(&stored);
    assert_eq!(
        table.state().await.documents[0].body,
        format!(r#"milo:blob:{{"key":"canonical/{digest}.json","sha256":"{digest}","bytes":{}}}"#, stored.len())
    );
    assert_eq!(store.get(&ctx, Kind::Runs, "large").await.unwrap(), Some(stored.clone()));
    let revisions = store.revisions(&ctx, Kind::Runs, "large", "p", 0, 1).await.unwrap();
    assert!(revisions.iter().eq([&stored]));
    // A blob that is not the one the reference names is not trusted, whatever its length is.
    let mut changed = stored.to_vec();
    changed[10] ^= 1;
    for other in [changed, [&*stored, b" "].concat()] {
        blobs.0.lock().unwrap().insert(format!("canonical/{digest}.json"), other.into());
        assert_refused(store.get(&ctx, Kind::Runs, "large").await, Code::NotReady);
    }
    // A store without blobs reads and writes none, and keeps a small body in its item.
    let inline = crate::support::store(&table);
    assert_refused(inline.get(&ctx, Kind::Runs, "large").await, Code::NotReady);
    let refused = put(&inline, &ctx, Kind::Runs, &with(&large, "id", "refused"), 0).await;
    assert_refused(refused, Code::NotReady);
    let small = put(&inline, &ctx, Kind::Runs, &document("small", "p"), 0).await.unwrap();
    let documents = table.state().await.documents;
    assert_eq!(documents.iter().map(|document| &*document.id).collect::<Vec<_>>(), ["large", "small"]);
    assert_eq!(documents[1].body.as_bytes(), &*small);
}

#[test]
fn the_kinds_are_those_of_the_record_contract() {
    let mut kinds: Vec<&str> = Kind::ALL.iter().map(|kind| kind.as_str()).collect();
    kinds.sort();
    let mut contract = cstore::kinds();
    contract.sort();
    assert_eq!(kinds, contract);
    assert_eq!(Kind::of::<cstore::Run>(), Kind::Runs);
    assert_eq!(Kind::of::<cstore::UiTestReport>(), Kind::UiTestReports);
}
