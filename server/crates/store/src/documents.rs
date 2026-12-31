//! Entity documents and their revisions.

use std::collections::HashMap;

use async_trait::async_trait;
use base::{Result, bail};
use bytes::Bytes;
use ctx::Ctx;
use domain::{Code, ensure, fail};
use futures::StreamExt;
use jsjson::Raw;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use table::name::{BODY, PROJECT, REMOVED, REVISION};
use table::{Item, Key, document_id, flag, number, ordered, partition, text};

use crate::changes::note_change;
use crate::items::Selection;
use crate::{Kind, Store, body};

/// The most documents, revisions or audit entries one page answers.
pub const PAGE_SIZE: usize = 200;
/// The page of revisions a caller asks for when it has no other limit.
pub const REVISION_PAGE_SIZE: usize = 100;
/// The largest body kept in the item itself, below DynamoDB's 400 KB for an item. A larger body goes to the canonical
/// blobs; a store without blobs refuses the write.
pub const INLINE_BODY_BYTES: usize = 256 * 1024;

/// What a stored body begins with when it is a [`BodyBlob`].
const BLOB_MARKER: &str = "milo:blob:";
/// How many reads one [`Store::get_many`] has under way at most.
const PARALLEL_READS: usize = 8;

const UNREADABLE_BODY: &str = "store: a stored body is not JSON";

/// References a body kept in the canonical blobs instead of its item.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BodyBlob {
    pub key: String,
    pub sha256: String,
    pub bytes: u64,
}

/// Keeps bodies too large for an item.
#[async_trait]
pub trait CanonicalBlobs: Send + Sync {
    async fn write(&self, ctx: &Ctx, body: Bytes) -> Result<BodyBlob>;
    async fn read(&self, ctx: &Ctx, reference: &BodyBlob) -> Result<Bytes>;
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The attributes both the document and its revision have.
fn attributes(project: &str, revision: i64, body: String) -> Item {
    Item::from([(PROJECT, text(project)), (REVISION, number(revision)), (BODY, text(body))])
}

impl Store {
    /// The document of the kind with the id as stored (as the record contract knows it); None when there is none.
    pub async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
        match self.latest(ctx, kind, id).await? {
            Some(latest) if !latest.has(REMOVED) => self.body(ctx, kind, latest).await.map(Some),
            _ => Ok(None),
        }
    }

    /// The document of the kind with the id; `not_found` when there is none.
    pub async fn require(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Raw> {
        self.get(ctx, kind, id).await?.ok_or_else(|| Code::NotFound.error())
    }

    /// The documents of the kind with the ids, by id; an id without a document has none.
    pub async fn get_many(&self, ctx: &Ctx, kind: Kind, mut ids: Vec<String>) -> Result<HashMap<String, Raw>> {
        ids.sort();
        ids.dedup();
        let reads = ids.into_iter().map(|id| async move {
            let body = self.get(ctx, kind, &id).await?;
            Ok(body.map(|body| (id, body)))
        });
        // Every read is awaited to its end; the failure of the first id is the answer.
        let found: Vec<Result<_>> = futures::stream::iter(reads).buffered(PARALLEL_READS).collect().await;
        found.into_iter().filter_map(Result::transpose).collect()
    }

    /// Up to `limit` (1 to [`PAGE_SIZE`]) documents of the kind whose id sorts after `after`, in the byte order of
    /// their ids: those of one project, or of every project.
    pub async fn page(
        &self,
        ctx: &Ctx,
        kind: Kind,
        project: Option<&str>,
        after: &str,
        limit: usize,
    ) -> Result<Vec<Raw>> {
        ensure((1..=PAGE_SIZE).contains(&limit), Code::InvalidInput)?;
        let found = self.documents(ctx, kind, project, after, Some(limit)).await?;
        self.bodies(ctx, kind, found).await
    }

    /// Every document of the kind, of one project or of all, in the byte order of their ids.
    pub async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        let found = self.documents(ctx, kind, project, "", None).await?;
        self.bodies(ctx, kind, found).await
    }

    /// The table keeps documents by project, so those of every project are read whole and ordered here.
    async fn documents(
        &self,
        ctx: &Ctx,
        kind: Kind,
        project: Option<&str>,
        after: &str,
        limit: Option<usize>,
    ) -> Result<Vec<Item>> {
        let partition = partition::documents(kind.as_str());
        if let Some(project) = project {
            // The sort keys of a project whose name begins with this one's begin with the prefix too.
            let keep = Box::new(move |document: &Item| document.text(PROJECT) == project);
            let (prefix, after) = (format!("{project}#"), after.to_owned());
            let selection = Selection { partition, prefix, after, limit, keep: Some(keep), ..Default::default() };
            return self.select(ctx, selection).await;
        }
        let keep = Box::new(move |document: &Item| document_id(document) > after);
        let selection = Selection { partition, keep: Some(keep), ..Default::default() };
        let mut found = self.select(ctx, selection).await?;
        found.sort_by(|a, b| document_id(a).cmp(document_id(b)));
        found.truncate(limit.unwrap_or(usize::MAX));
        Ok(found)
    }

    /// Stores the value (a JSON object with the strings `id` and `projectId`) as the document's next revision and
    /// answers it as stored. `expected` is the revision the caller read; 0 creates a document that must not exist. A
    /// document created again (a removed membership) continues after its last recorded revision, so earlier history
    /// is kept, not replaced. It needs a transaction; a document changed since `expected` fails with a conflict.
    pub async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        self.require_transaction(ctx)?;
        let (id, project) = body::identity(&value)?;
        let latest = self.latest(ctx, kind, &id).await?;
        let current = latest.as_ref().filter(|latest| !latest.has(REMOVED));
        let as_expected = match current {
            Some(current) => {
                expected != 0 && current.number(REVISION) == expected && current.text(PROJECT) == project
            }
            None => expected == 0,
        };
        ensure(as_expected, Code::Conflict)?;
        let revision = latest.as_ref().map_or(0, |latest| latest.number(REVISION)) + 1;
        let stored = Bytes::from(body::with_revision(&value, revision)?);
        if let Some(records) = &self.records {
            ensure((records.check)(kind.as_str(), &stored).is_ok(), Code::InternalError)?;
        }
        let document = attributes(&project, revision, self.encode(ctx, &stored).await?);
        self.put_item(ctx, Key::document(kind.as_str(), &project, &id), document.clone())?;
        self.put_revision(ctx, kind, &id, revision, document)?;
        note_change(ctx, kind);
        Ok(Raw::new(stored))
    }

    /// Writes the document's last revision.
    fn put_revision(&self, ctx: &Ctx, kind: Kind, id: &str, revision: i64, value: Item) -> Result<()> {
        self.put_item(ctx, Key::revision(kind.as_str(), id, revision), value.clone())?;
        let partition = partition::revisions(kind.as_str(), id);
        self.require_transaction(ctx)?.with(|state| state.remember(partition, Some(value)))
    }

    /// Up to `limit` (1 to [`PAGE_SIZE`]) revisions of the project's document after the revision `after`, oldest
    /// first.
    pub async fn revisions(
        &self,
        ctx: &Ctx,
        kind: Kind,
        id: &str,
        project: &str,
        after: i64,
        limit: usize,
    ) -> Result<Vec<Raw>> {
        ensure(after >= 0 && (1..=PAGE_SIZE).contains(&limit), Code::InvalidInput)?;
        let selection = Selection {
            partition: partition::revisions(kind.as_str(), id),
            after: ordered(after),
            limit: Some(limit),
            keep: Some(Box::new(|revision| revision.text(PROJECT) == project)),
            ..Default::default()
        };
        let found = self.select(ctx, selection).await?;
        self.bodies(ctx, kind, found).await
    }

    /// Deletes the membership; its revisions stay. It needs a transaction.
    pub async fn remove_membership(&self, ctx: &Ctx, id: &str) -> Result<()> {
        self.require_transaction(ctx)?;
        let kind = Kind::Memberships;
        let latest = self.latest(ctx, kind, id).await?.filter(|latest| !latest.has(REMOVED));
        let Some(latest) = latest else { return Ok(()) };
        let document = Key::document(kind.as_str(), latest.text(PROJECT), id);
        let revision = latest.number(REVISION);
        self.put_revision(ctx, kind, id, revision, latest.with(REMOVED, flag()))?;
        self.remove_item(ctx, document)
    }

    /// The last recorded revision of a document; None when it never existed. It holds the document's current body
    /// unless the document was removed.
    async fn latest(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Item>> {
        let partition = partition::revisions(kind.as_str(), id);
        let attempt = self.transaction_of(ctx)?;
        if let Some(attempt) = attempt
            && let Some(read) = attempt.with(|state| state.latest(&partition))?
        {
            return Ok(read);
        }
        let last =
            Selection { partition: partition.clone(), descending: true, limit: Some(1), ..Default::default() };
        let latest = self.select(ctx, last).await?.pop();
        if let Some(attempt) = attempt {
            attempt.with(|state| state.remember(partition, latest.clone()))?;
        }
        Ok(latest)
    }

    async fn bodies(&self, ctx: &Ctx, kind: Kind, items: Vec<Item>) -> Result<Vec<Raw>> {
        let mut bodies = Vec::with_capacity(items.len());
        for item in items {
            bodies.push(self.body(ctx, kind, item).await?);
        }
        Ok(bodies)
    }

    /// The item's body as the record contract knows it: a later release's fields are left out, so no reader sees them
    /// and no rewrite carries them.
    async fn body(&self, ctx: &Ctx, kind: Kind, mut item: Item) -> Result<Raw> {
        let body = self.decode(ctx, item.take_text(BODY)).await?;
        Ok(Raw::new(match &self.records {
            Some(records) => (records.known)(kind.as_str(), body),
            None => body,
        }))
    }

    async fn decode(&self, ctx: &Ctx, body: String) -> Result<Bytes> {
        let text = match body.strip_prefix(BLOB_MARKER) {
            Some(reference) => self.referenced(ctx, reference).await?,
            None => Bytes::from(body),
        };
        if !body::is_json(&text) {
            bail!("{UNREADABLE_BODY}");
        }
        Ok(text)
    }

    /// The body in the canonical blobs; not ready when it is not the one the reference names.
    async fn referenced(&self, ctx: &Ctx, reference: &str) -> Result<Bytes> {
        let Some(blobs) = &self.blobs else { return fail(Code::NotReady) };
        let Ok(reference) = jsjson::decode::<BodyBlob>(reference.as_bytes()) else { bail!("{UNREADABLE_BODY}") };
        let text = blobs.read(ctx, &reference).await?;
        ensure(text.len() as u64 == reference.bytes && sha256_hex(&text) == reference.sha256, Code::NotReady)?;
        Ok(text)
    }

    /// The body as its item holds it: itself, or a reference to the canonical blob it was written to.
    async fn encode(&self, ctx: &Ctx, stored: &Bytes) -> Result<String> {
        if stored.len() <= INLINE_BODY_BYTES {
            return Ok(String::from_utf8_lossy(stored).into_owned());
        }
        let Some(blobs) = &self.blobs else { return fail(Code::NotReady) };
        let reference = blobs.write(ctx, stored.clone()).await?;
        Ok(format!("{BLOB_MARKER}{}", jsjson::encode(&reference)?))
    }
}
