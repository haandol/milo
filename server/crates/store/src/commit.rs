//! How a transaction's writes are committed: every commit is one conditional update of the installation's fence.

use base::{Result, bail};
use ctx::Ctx;
use table::name::{EPOCH, PARTS, PENDING, REMOVED, SEQUENCE, WRAPPED};
use table::{Action, Check, Item, Key, Refusal, Update, flag, number, partition, text};

use crate::Store;
use crate::items::Selection;
use crate::transaction::{FenceMoved, canceled_for, lost_to_another, retry_wait};

/// One DynamoDB transaction holds 100 actions and 4 MB. A chunk of writes leaves one action for the fence and room
/// for what the size estimate does not count.
const CHUNK_WRITES: usize = 99;
const CHUNK_BYTES: usize = 3 << 20;
/// How often one step of a decided commit is tried against others that apply the same commit.
const APPLY_ATTEMPTS: u32 = 8;

/// A decided commit whose recorded writes are missing: the table lost records.
const INCOMPLETE_COMMIT: &str = "store: a pending commit is incomplete";

/// One item a transaction puts, or deletes when there is none.
#[derive(Clone)]
pub struct Write {
    pub key: Key,
    pub item: Option<Item>,
}

impl Write {
    fn size(&self) -> usize {
        match &self.item {
            Some(item) => item.size(),
            None => self.key.partition.len() + self.key.sort.len(),
        }
    }

    fn action(&self) -> Action {
        match &self.item {
            Some(item) => Action::Put(item.clone()),
            None => Action::Delete(self.key.clone()),
        }
    }
}

/// Divides writes into parts that one DynamoDB transaction holds beside its condition.
fn chunks(writes: &[Write]) -> Vec<&[Write]> {
    let mut parts = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (at, write) in writes.iter().enumerate() {
        let bytes = write.size();
        if at > start && (at - start == CHUNK_WRITES || size + bytes > CHUNK_BYTES) {
            parts.push(&writes[start..at]);
            (start, size) = (at, 0);
        }
        size += bytes;
    }
    parts.push(&writes[start..]);
    parts
}

/// The installation's one record that every commit is conditioned on.
pub struct Fence {
    exists: bool,
    /// Counts the commits.
    epoch: i64,
    /// The last audit entry's number.
    pub sequence: i64,
    /// The decided commit whose writes may not all be applied yet.
    pending: Option<Pending>,
}

struct Pending {
    commit: String,
    /// How many writes it has.
    parts: i64,
}

impl Fence {
    /// The fence's update that decides a commit: it is made only while the epoch is still the one the transaction
    /// began on. `pending` names the commit when its writes are applied after it.
    fn advanced(&self, sequence: i64, pending: Option<Pending>) -> Update {
        let mut update = Update {
            key: Key::fence(),
            change: "SET #epoch=:next, #sequence=:sequence".to_owned(),
            condition: format!("{} AND attribute_not_exists(#pending)", self.unmoved_condition()),
            names: vec![("#epoch", EPOCH), ("#sequence", SEQUENCE), ("#pending", PENDING)],
            values: vec![(":next", number(self.epoch + 1)), (":sequence", number(sequence))],
        };
        update.values.extend(self.unmoved_value());
        if let Some(Pending { commit, parts }) = pending {
            update.change.push_str(", #pending=:pending, #parts=:parts");
            update.names.push(("#parts", PARTS));
            update.values.extend([(":pending", text(commit)), (":parts", number(parts))]);
        }
        update
    }

    /// The check that the epoch is still the one the transaction began on.
    fn unmoved(&self) -> Check {
        Check {
            key: Key::fence(),
            condition: self.unmoved_condition().to_owned(),
            names: vec![("#epoch", EPOCH)],
            values: self.unmoved_value().into_iter().collect(),
        }
    }

    fn unmoved_condition(&self) -> &'static str {
        if self.exists { "#epoch=:epoch" } else { "attribute_not_exists(#epoch)" }
    }

    fn unmoved_value(&self) -> Option<(&'static str, table::AttributeValue)> {
        self.exists.then(|| (":epoch", number(self.epoch)))
    }
}

/// The check that the commit is still the pending one.
fn still_pending(commit: &str) -> Check {
    Check {
        key: Key::fence(),
        condition: "#pending=:pending".to_owned(),
        names: vec![("#pending", PENDING)],
        values: vec![(":pending", text(commit))],
    }
}

/// The fence's update that ends the pending commit once its writes are applied.
fn cleared(commit: &str) -> Update {
    let Check { key, condition, mut names, values } = still_pending(commit);
    names.push(("#parts", PARTS));
    Update { key, change: "REMOVE #pending, #parts".to_owned(), condition, names, values }
}

/// The write as an item of the commit's journal: the item to put, or the key of the one to delete.
fn journaled(commit: &str, part: usize, write: &Write) -> Write {
    let key = Key::journal(commit, part);
    let wrapped = write.item.clone().unwrap_or_else(|| write.key.item());
    let mut item = key.item().with(WRAPPED, table::AttributeValue::M(wrapped.into_attributes()));
    if write.item.is_none() {
        item.set(REMOVED, flag());
    }
    Write { key, item: Some(item) }
}

/// The write a journal item holds; None when it holds none.
fn recorded(part: &Item) -> Option<Write> {
    let item = part.nested(WRAPPED)?;
    Some(Write { key: item.key(), item: (!part.has(REMOVED)).then_some(item) })
}

impl Store {
    pub(crate) async fn read_fence(&self, ctx: &Ctx) -> Result<Fence> {
        let item = self.database.get(ctx, &Key::fence()).await?;
        let exists = item.is_some();
        let item = item.unwrap_or_default();
        let commit = item.text(PENDING);
        let pending = Pending { commit: commit.to_owned(), parts: item.number(PARTS) };
        Ok(Fence {
            exists,
            epoch: item.number(EPOCH),
            sequence: item.number(SEQUENCE),
            pending: (!commit.is_empty()).then_some(pending),
        })
    }

    /// Reads the fence, first finishing a decided commit that another process left unapplied.
    pub(crate) async fn settled_fence(&self, ctx: &Ctx) -> Result<Fence> {
        loop {
            let current = self.read_fence(ctx).await?;
            match &current.pending {
                Some(pending) => self.apply(ctx, pending).await?,
                None => return Ok(current),
            }
        }
    }

    /// Whether another commit was decided since the fence was read.
    pub(crate) async fn moved(&self, ctx: &Ctx, began: &Fence) -> Result<bool> {
        Ok(self.read_fence(ctx).await?.epoch != began.epoch)
    }

    /// Applies all the writes, or none when another commit was decided since the transaction began.
    pub(crate) async fn commit(&self, ctx: &Ctx, began: &Fence, writes: &[Write], sequence: i64) -> Result<()> {
        if chunks(writes).len() > 1 {
            return self.commit_large(ctx, began, writes, sequence).await;
        }
        self.transact(ctx, Action::Update(began.advanced(sequence, None)), writes).await
    }

    /// Makes the writes in one DynamoDB transaction with a condition on the fence; a refused condition is
    /// [`FenceMoved`].
    async fn transact(&self, ctx: &Ctx, fence: Action, writes: &[Write]) -> Result<()> {
        let actions = std::iter::once(fence).chain(writes.iter().map(Write::action)).collect();
        self.database.transact(ctx, actions).await.map_err(|error| {
            if canceled_for(&error, &["ConditionalCheckFailed"]) { FenceMoved.into() } else { error }
        })
    }

    /// Commits more writes than one DynamoDB transaction holds. It records them as the journal of a commit, decides
    /// that commit with one conditional write of the fence, and then applies it. Until the decision nobody reads the
    /// journal; after it, whoever begins a transaction finishes applying it first.
    async fn commit_large(&self, ctx: &Ctx, began: &Fence, writes: &[Write], sequence: i64) -> Result<()> {
        let mut name = [0; 16];
        getrandom::fill(&mut name)?;
        let commit = hex::encode(name);
        let journal: Vec<Write> =
            writes.iter().enumerate().map(|(part, write)| journaled(&commit, part, write)).collect();
        for part in chunks(&journal) {
            if let Err(error) = self.transact(ctx, Action::Check(began.unmoved()), part).await {
                self.discard(ctx, &commit, writes.len()).await;
                return Err(error);
            }
        }
        // The decision is a transaction of one write because a transaction has an idempotency token: a retry after a
        // lost answer is not refused by its own success.
        let pending = || Pending { commit: commit.clone(), parts: writes.len() as i64 };
        let decision = Action::Update(began.advanced(sequence, Some(pending())));
        if let Err(error) = self.transact(ctx, decision, &[]).await {
            if lost_to_another(&error) {
                self.discard(ctx, &commit, writes.len()).await;
            }
            // After any other failure the decision may have been made: the journal stays for whoever finds it pending.
            return Err(error);
        }
        // The commit is decided. What is not applied now, for a failure or a stop, the next transaction applies
        // before it reads anything; that is no failure of this commit.
        let _ = self.apply(&ctx.without_cancel(), &pending()).await;
        Ok(())
    }

    /// Applies the decided commit's writes, clears it from the fence and deletes its journal. Several processes may
    /// do it at once: the writes are the same, and none is applied once the commit is cleared.
    async fn apply(&self, ctx: &Ctx, pending: &Pending) -> Result<()> {
        let commit = &*pending.commit;
        let journal = self.stored(ctx, &Selection::all(partition::journal(commit)), &Default::default()).await?;
        if journal.len() as i64 != pending.parts {
            let current = self.read_fence(ctx).await?.pending;
            if current.is_some_and(|current| current.commit == commit) {
                bail!("{INCOMPLETE_COMMIT}");
            }
            return Ok(());
        }
        let Some(writes) = journal.iter().map(recorded).collect::<Option<Vec<Write>>>() else {
            bail!("{INCOMPLETE_COMMIT}");
        };
        for part in chunks(&writes) {
            let apply = || self.transact(ctx, Action::Check(still_pending(commit)), part);
            match self.against_others(ctx, apply).await {
                // Another process finished it.
                Err(error) if error.is(&FenceMoved) => return Ok(()),
                applied => applied?,
            }
        }
        match self.against_others(ctx, || self.database.update(ctx, cleared(commit))).await {
            Err(error) if !error.is(&Refusal::ConditionFailed) => return Err(error),
            _ => {}
        }
        self.discard(ctx, commit, journal.len()).await;
        Ok(())
    }

    /// Makes one step of a decided commit, and makes it again while others that apply the same commit are in its way.
    async fn against_others<F>(&self, ctx: &Ctx, step: impl Fn() -> F) -> Result<()>
    where
        F: Future<Output = Result<()>>,
    {
        let mut attempt = 1;
        loop {
            let Err(error) = step().await else { return Ok(()) };
            if error.is(&FenceMoved) || !lost_to_another(&error) || attempt == APPLY_ATTEMPTS {
                return Err(error);
            }
            ctx.sleep(retry_wait(attempt - 1, &self.jitter)).await?;
            attempt += 1;
        }
    }

    /// Deletes the journal of a commit nobody needs any more. What a failure leaves is never read again.
    async fn discard(&self, ctx: &Ctx, commit: &str, parts: usize) {
        let ctx = ctx.without_cancel();
        let keys: Vec<Key> = (0..parts).map(|part| Key::journal(commit, part)).collect();
        for keys in keys.chunks(CHUNK_WRITES) {
            let actions = keys.iter().cloned().map(Action::Delete).collect();
            if self.database.transact(&ctx, actions).await.is_err() {
                return;
            }
        }
    }
}
