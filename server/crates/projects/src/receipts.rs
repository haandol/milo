//! External writes under receipts: a write is admitted, sent once, and from then on only read back.
//!
//! A receipt is `sent` once its write is admitted, with `transmissionStarted` right before it goes out. It ends
//! `confirmed` with the outcome, `failed` when nothing reached the provider or the provider certainly refused it, or
//! `unknown` until a read, or an administrator, establishes what became of it.

use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use base::{Error, Result};
use connectors::source::{Authority, CommitLimitExceeded};
use cstore::{Operation, OperationKind, OperationState};
use ctx::Ctx;
use domain::{Code, ensure, fail};
use jsjson::{Object, Value, stringify};
use platform::{Context, hash_text};
use records::{Entry, listed, put, required, stored};
use store::atomic;

/// Whether an admitted write may have reached the provider: it is not released, or it started transmission and neither
/// an administrator settled it as not applied since nor the provider certainly refused it. Such a write is settled by
/// reads alone.
pub fn may_have_applied(operation: &Operation) -> bool {
    let is_settled = operation.settlement.is_value();
    let is_refused = operation.refused == Some(true);
    operation.state != OperationState::Failed || (operation.transmission_started && !is_settled && !is_refused)
}

/// The id of the receipt of a project's write of one kind and key.
pub fn receipt_id(project_id: &str, kind: OperationKind, key: &str) -> String {
    hash_text(format!("{project_id}:{}:{key}", kind.as_str()))
}

/// The key of the next write in base's sequence (`base:1`, `base:2`, …): the first whose receipt is not confirmed. A
/// confirmed receipt is a write that is done, so the same write made again for a later decision gets a receipt of its
/// own; one that is still unclear keeps its key, so it is read back and never sent again.
pub async fn sequenced(
    ctx: &Ctx,
    context: &Context,
    project_id: &str,
    kind: OperationKind,
    base: &str,
) -> Result<String> {
    let mut step: u64 = 1;
    loop {
        let key = format!("{base}:{step}");
        let receipt = stored::<Operation>(ctx, &*context.store, &receipt_id(project_id, kind, &key)).await?;
        if receipt.is_none_or(|receipt| receipt.value.state != OperationState::Confirmed) {
            return Ok(key);
        }
        step += 1;
    }
}

/// What names an external write, and what its receipt keeps of it.
#[derive(Clone, Copy)]
pub struct Receipt<'a> {
    pub actor_id: &'a str,
    pub project_id: &'a str,
    pub kind: OperationKind,
    pub key: &'a str,
    pub target_id: &'a str,
    /// What the write is: another one under the same key is a conflict.
    pub fingerprint: &'a str,
    /// For a commit-writing receipt, what reading it back by itself needs (a `WriteIntent` record).
    pub intent: Option<&'a Object>,
    /// For a tier write's receipt, what reading it back by itself needs (a `TierWrite` record).
    pub tier_write: Option<&'a Object>,
    /// The call only reads an earlier receipt back; it never admits a new write.
    pub read_only: bool,
}

impl Receipt<'_> {
    fn id(&self) -> String {
        receipt_id(self.project_id, self.kind, self.key)
    }
}

/// One external write a project makes under its receipt.
#[async_trait]
pub trait ExternalWrite: Send + Sync {
    type Outcome: Send + Sync;

    /// Refuses a write that may not be made: runs in the admitting transaction and again right before transmission.
    async fn guard(&self, ctx: &Ctx) -> Result<()>;

    /// Refuses a write that may not begin now: runs after [`guard`](ExternalWrite::guard) until the transmission started. A
    /// write of several parts that began goes on to its end, since one cut off between them could be neither finished nor
    /// settled later.
    async fn may_begin(&self, _ctx: &Ctx) -> Result<()> {
        Ok(())
    }

    /// Sends the write. It asks the authority right before transmission, which refuses once the admission is no longer
    /// this call's, and sends nothing without its consent.
    async fn send(&self, ctx: &Ctx, authority: &dyn Authority) -> Result<Self::Outcome>;

    /// Reads the write's outcome; None while reads cannot establish it.
    async fn read_back(&self, ctx: &Ctx) -> Result<Option<Self::Outcome>>;

    /// What a confirmed receipt keeps of an outcome.
    fn kept(&self, outcome: &Self::Outcome) -> Value;
}

/// Performs one external write under its receipt. A receipt that may have reached the provider is only read back, never
/// sent again; another write under its key is a conflict, and an outcome reads cannot establish is `outcome_unknown`.
/// Otherwise the write is admitted and sent. A read-only call reads such a receipt back the same way but never admits a
/// new write: one an administrator settled as not applied, or restart recovery released, since the call read it answers
/// `conflict` and stays as it is.
///
/// A write that fails before its transmission started releases its receipt as failed; one the provider certainly
/// refused after it started (a commit past its limits) fails as refused and holds no later write back. Any other failure
/// after transmission started leaves the receipt unknown until a read establishes the outcome; the write is never sent
/// again.
///
/// The call must be awaited to its end: one given up after the admission leaves its receipt `sent`, which only restart
/// recovery releases, or a read or an administrator settles once its transmission started.
pub async fn perform<W: ExternalWrite + ?Sized>(
    ctx: &Ctx,
    context: &Context,
    receipt: &Receipt<'_>,
    write: &W,
) -> Result<W::Outcome> {
    let id = &receipt.id();
    let existing = stored::<Operation>(ctx, &*context.store, id).await?;
    if let Some(sent) = existing.as_ref().filter(|existing| may_have_applied(&existing.value)) {
        ensure(sent.value.fingerprint == receipt.fingerprint, Code::Conflict)?;
        let outcome = write.read_back(ctx).await?.ok_or(Code::OutcomeUnknown)?;
        confirm(ctx, context, id, &write.kept(&outcome)).await?;
        return Ok(outcome);
    }
    if receipt.read_only {
        return fail(Code::Conflict);
    }
    let revision = admit(ctx, context, receipt, id, write, existing.as_ref()).await?;
    let transmission =
        Transmission { context, id, write, progress: Mutex::new(Progress { revision, is_started: false }) };
    match transmission.send(ctx).await {
        Ok(outcome) => Ok(outcome),
        Err(error) => transmission.recover(ctx, error).await,
    }
}

/// Admits the write: its receipt is `sent` and not yet transmitted. Answers the revision that marks the admission as
/// this call's.
async fn admit<W: ExternalWrite + ?Sized>(
    ctx: &Ctx,
    context: &Context,
    receipt: &Receipt<'_>,
    id: &str,
    write: &W,
    released: Option<&Entry<Operation>>,
) -> Result<f64> {
    let admission =
        context.write(ctx, receipt.actor_id, receipt.project_id, "external.admitted", id, |ctx| async move {
            write.guard(&ctx).await?;
            write.may_begin(&ctx).await?;
            let expected = released.map_or(0.0, |released| released.value.revision);
            let admitted = admitted_record(context, receipt, id, released);
            Ok(put::<Operation>(&ctx, &*context.store, admitted, expected).await?.value.revision)
        });
    admission.await
}

/// The receipt of a new admission, over the record of an earlier one that was released. It is updated now, so recovery
/// can tell an admission no invocation can still send.
fn admitted_record(
    context: &Context,
    receipt: &Receipt<'_>,
    id: &str,
    released: Option<&Entry<Operation>>,
) -> Object {
    let object_or_null = |object: Option<&Object>| object.map_or(Value::Null, |object| object.clone().into());
    let record = match released {
        Some(released) => released.object().clone(),
        None => context.entity(receipt.project_id, id).object(),
    };
    let mut record = record
        .with("key", receipt.key)
        .with("kind", receipt.kind.as_str())
        .with("actorId", receipt.actor_id)
        .with("targetId", receipt.target_id)
        .with("state", OperationState::Sent.as_str())
        .with("fingerprint", receipt.fingerprint)
        .with("result", Value::Null)
        .with("transmissionStarted", false)
        .with("settlement", Value::Null)
        .with("intent", object_or_null(receipt.intent));
    if receipt.tier_write.is_some() || record.truthy("tierWrite") {
        record.set("tierWrite", object_or_null(receipt.tier_write));
    }
    record.with("updatedAt", context.now())
}

/// The transmission of one admission. It is the authority the write is sent under.
struct Transmission<'a, W: ?Sized> {
    context: &'a Context,
    id: &'a str,
    write: &'a W,
    progress: Mutex<Progress>,
}

/// How far an admission got, as its committed transactions left it.
#[derive(Clone, Copy)]
struct Progress {
    /// The receipt's revision while the admission is this call's.
    revision: f64,
    is_started: bool,
}

#[async_trait]
impl<W: ExternalWrite + ?Sized> Authority for Transmission<'_, W> {
    /// Lets the write go out, and records that it does, while its guard still passes and the receipt is this admission's:
    /// one that restart recovery released as unsent, that a read confirmed or that a later admission took over is never
    /// sent by this call.
    ///
    /// The progress moves only once the transaction is known to be committed. An attempt that lost to another writer
    /// changed nothing; a commit whose outcome is uncertain lets nothing go out, and leaves a receipt that is either this
    /// admission's, still unsent, or one that only reads settle.
    async fn check(&self, ctx: &Ctx) -> Result<()> {
        let store = &*self.context.store;
        let admitted = self.progress().revision;
        let transaction = atomic(store, ctx, |ctx| async move {
            self.write.guard(&ctx).await?;
            let receipt = required::<Operation>(&ctx, store, self.id).await?;
            let is_ours = receipt.value.state == OperationState::Sent && receipt.value.revision == admitted;
            ensure(is_ours, Code::Conflict)?;
            if receipt.value.transmission_started {
                return Ok(admitted);
            }
            self.write.may_begin(&ctx).await?;
            let started =
                receipt.object().clone().with("transmissionStarted", true).with("updatedAt", self.context.now());
            Ok(put::<Operation>(&ctx, store, started, admitted).await?.value.revision)
        });
        let revision = transaction.await?;
        *self.progress.lock().unwrap_or_else(PoisonError::into_inner) = Progress { revision, is_started: true };
        Ok(())
    }
}

impl<W: ExternalWrite + ?Sized> Transmission<'_, W> {
    fn progress(&self) -> Progress {
        *self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn send(&self, ctx: &Ctx) -> Result<W::Outcome> {
        let outcome = self.write.send(ctx, self).await?;
        self.confirm(ctx, &outcome).await?;
        Ok(outcome)
    }

    async fn confirm(&self, ctx: &Ctx, outcome: &W::Outcome) -> Result<()> {
        confirm(ctx, self.context, self.id, &self.write.kept(outcome)).await
    }

    /// Settles the receipt of a write that failed, and answers what the call does: the failure, or the outcome when a
    /// read establishes one. A receipt that cannot be settled is a failure of its own.
    async fn recover(&self, ctx: &Ctx, error: Error) -> Result<W::Outcome> {
        let Progress { revision, is_started } = self.progress();
        if !is_started {
            self.settle(ctx, |receipt| {
                let is_ours = receipt.value.revision == revision && !receipt.value.transmission_started;
                is_ours.then(|| receipt.object().clone().with("state", OperationState::Failed.as_str()))
            })
            .await?;
            return Err(error);
        }
        if error.has::<CommitLimitExceeded>() {
            self.settle(ctx, |receipt| {
                let is_ours = receipt.value.revision == revision && receipt.value.state == OperationState::Sent;
                is_ours.then(|| {
                    receipt.object().clone().with("state", OperationState::Failed.as_str()).with("refused", true)
                })
            })
            .await?;
            return Err(error);
        }
        self.settle(ctx, |receipt| {
            let is_open = receipt.value.state != OperationState::Confirmed;
            is_open.then(|| receipt.object().clone().with("state", OperationState::Unknown.as_str()))
        })
        .await?;
        // The write may have been applied: a read that fails too leaves the receipt until another can establish it.
        self.read_outcome(ctx).await.ok().flatten().ok_or_else(|| Code::OutcomeUnknown.error())
    }

    async fn settle(
        &self,
        ctx: &Ctx,
        change: impl Fn(&Entry<Operation>) -> Option<Object> + Send + Sync,
    ) -> Result<()> {
        rewrite(ctx, self.context, self.id, |receipt| Ok(change(receipt))).await?;
        Ok(())
    }

    async fn read_outcome(&self, ctx: &Ctx) -> Result<Option<W::Outcome>> {
        let outcome = self.write.read_back(ctx).await?;
        if let Some(outcome) = &outcome {
            self.confirm(ctx, outcome).await?;
        }
        Ok(outcome)
    }
}

/// Reads an admitted write back by its receipt alone, as [`perform`] does for a repeated call, but never admits or sends
/// anything: a receipt that may have reached the provider and is not confirmed yet is confirmed with what `outcome`
/// establishes (a tier write as unrecorded until the caller records it), of which it keeps `kept`. Answers that outcome,
/// or None while reads cannot establish it. None also when the receipt is confirmed already or no longer may have
/// applied: `outcome` is not awaited then, and a settlement or another read that came meanwhile stands.
pub async fn read_back<T: Send + Sync>(
    ctx: &Ctx,
    context: &Context,
    id: &str,
    outcome: impl Future<Output = Result<Option<T>>> + Send,
    kept: impl Fn(&T) -> Value + Send + Sync,
) -> Result<Option<T>> {
    let receipt = stored::<Operation>(ctx, &*context.store, id).await?;
    let is_open = |receipt: &Entry<Operation>| {
        receipt.value.state != OperationState::Confirmed && may_have_applied(&receipt.value)
    };
    if !receipt.is_some_and(|receipt| is_open(&receipt)) {
        return Ok(None);
    }
    let Some(outcome) = outcome.await? else { return Ok(None) };
    let kept = &kept(&outcome);
    let is_confirmed = rewrite(ctx, context, id, |receipt| {
        let is_unsettled = matches!(receipt.value.state, OperationState::Sent | OperationState::Unknown);
        is_unsettled.then(|| confirmed_record(receipt.object(), kept)).transpose()
    })
    .await?;
    Ok(is_confirmed.then_some(outcome))
}

/// Confirms the receipt with what it keeps of the outcome; one confirmed already stays as it is.
async fn confirm(ctx: &Ctx, context: &Context, id: &str, kept: &Value) -> Result<()> {
    rewrite(ctx, context, id, |receipt| {
        let is_open = receipt.value.state != OperationState::Confirmed;
        is_open.then(|| confirmed_record(receipt.object(), kept)).transpose()
    })
    .await?;
    Ok(())
}

/// The receipt confirmed with what it keeps of the outcome, as JSON text (null for a value without JSON). A tier write
/// stays unrecorded until Milo's pull request record of what it left is written, so a record that fails after the
/// provider confirmed the write is read back later.
fn confirmed_record(receipt: &Object, kept: &Value) -> Result<Object> {
    let text = if kept.is_undefined() { Value::Null } else { stringify(kept)?.into() };
    let is_tier_write = receipt.truthy("tierWrite");
    let confirmed = receipt.clone().with("state", OperationState::Confirmed.as_str()).with("result", text);
    Ok(if is_tier_write { confirmed.with("unrecorded", true) } else { confirmed })
}

/// Writes, in one transaction, the receipt as `change` makes it from its current record, updated now; None leaves it.
/// Answers whether it was written.
async fn rewrite(
    ctx: &Ctx,
    context: &Context,
    id: &str,
    change: impl Fn(&Entry<Operation>) -> Result<Option<Object>> + Send + Sync,
) -> Result<bool> {
    let store = &*context.store;
    let change = &change;
    let transaction = atomic(store, ctx, |ctx| async move {
        let receipt = required::<Operation>(&ctx, store, id).await?;
        let Some(next) = change(&receipt)? else { return Ok(false) };
        put::<Operation>(&ctx, store, next.with("updatedAt", context.now()), receipt.value.revision).await?;
        Ok(true)
    });
    transaction.await
}

/// Releases, after a restart, every admitted write that never started transmission as failed: nothing reached the
/// provider, so the same write can be admitted again under a fresh check of the current authority. A write that started
/// transmission keeps its receipt for reads to settle. Only an admission older than `admitted_before` (milliseconds;
/// infinity for all) is released: a younger one may belong to an invocation that still runs, and is left to send or fail
/// on its own (its transmission checks the receipt's revision, so even a released admission never sends). Answers the
/// released receipts as stored.
pub async fn release_unsent_operations(
    ctx: &Ctx,
    context: &Context,
    admitted_before: f64,
) -> Result<Vec<Entry<Operation>>> {
    let store = &*context.store;
    let transaction = atomic(store, ctx, |ctx| async move {
        let mut released = Vec::new();
        for receipt in listed::<Operation>(&ctx, store, None).await? {
            let is_unsent = receipt.value.state == OperationState::Sent && !receipt.value.transmission_started;
            if !is_unsent || receipt.value.updated_at >= admitted_before {
                continue;
            }
            let next = receipt.object().clone();
            let next = next.with("state", OperationState::Failed.as_str()).with("updatedAt", context.now());
            released.push(put(&ctx, store, next, receipt.value.revision).await?);
        }
        Ok(released)
    });
    transaction.await
}
