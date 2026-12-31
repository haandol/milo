//! What a run cost is frozen by the write that ends it, whichever feature writes that end: every run write goes through
//! a context's store, which keeps the rule below, so no path that ends a run can leave the estimate out or fill it in
//! later at other prices.
//!
//! - A write that ends a run (its record is completed, failed or cancelled, while the stored one is not, or there is
//!   none) sets `costEstimate` to the estimate at the installation's prices now, or removes it while a price is unset.
//! - A write of a run that stays ended keeps the stored estimate, or its absence, whatever the writer sent.
//! - A write of a run that is not ended removes it: a resumed run is estimated again when it ends again.
//!
//! Each run a write ended is reported to the [`RunEndObserver`] once the outermost transaction it was written in
//! committed.

use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use async_trait::async_trait;
use base::Result;
use cstore::{Run, RunCostEstimate, RunStatus};
use ctx::Ctx;
use domain::{Code, run_ended};
use futures::FutureExt;
use indexmap::IndexMap;
use jsjson::{Object, Raw, Value};
use rules::run_cost::{Prices, estimate};
use store::{Boxed, Kind, Transactions, atomic};

use crate::{Clock, StateStore};

const COST_ESTIMATE: &str = "costEstimate";

/// Told of each run a write ended, after its transaction committed. It only observes: whatever it does, the write stays.
#[async_trait]
pub trait RunEndObserver: Send + Sync {
    async fn run_ended(&self, ctx: &Ctx, run: &Run);
}

/// How runs end in one installation: the prices, the clock, and who is told.
pub struct RunEnds {
    pub prices: Prices,
    pub clock: Clock,
    observer: Mutex<Option<Weak<dyn RunEndObserver>>>,
}

/// What a write does to a run.
#[derive(Clone, Copy, PartialEq)]
enum Effect {
    NotEnded,
    Ends,
    StaysEnded,
}

/// A run write under the rule: the record to write, its id and what the write does.
struct RunWrite {
    record: Raw,
    id: String,
    effect: Effect,
}

impl RunEnds {
    pub fn new(prices: Prices, clock: Clock) -> RunEnds {
        RunEnds { prices, clock, observer: Mutex::new(None) }
    }

    pub fn set_observer(&self, observer: Weak<dyn RunEndObserver>) {
        *self.observer.lock().unwrap_or_else(PoisonError::into_inner) = Some(observer);
    }

    /// The record about to be written, under the rule. One that is no object is written as it is.
    async fn frozen(&self, ctx: &Ctx, store: &dyn StateStore, record: Raw) -> Result<RunWrite> {
        let Some(object) = record.object() else {
            return Ok(RunWrite { record, id: String::new(), effect: Effect::NotEnded });
        };
        let id = object.text("id");
        if !has_ended(&object) {
            return Ok(RunWrite { record: with_estimate(object, record, None), id, effect: Effect::NotEnded });
        }
        if let Some(stored) = store.get(ctx, Kind::Runs, &id).await? {
            let stored = stored.object().ok_or(Code::InternalError)?;
            if has_ended(&stored) {
                let kept = stored.get(COST_ESTIMATE).filter(|kept| !kept.is_null()).cloned();
                return Ok(RunWrite {
                    record: with_estimate(object, record, kept),
                    id,
                    effect: Effect::StaysEnded,
                });
            }
        }
        // A record outside the contract gets no estimate; the store decides whether it is written.
        let Ok(run) = cstore::decode::<Run>(&record) else {
            return Ok(RunWrite { record, id, effect: Effect::Ends });
        };
        let estimate = estimate(&run, self.prices, (self.clock)() as f64).map(estimate_object);
        Ok(RunWrite { record: with_estimate(object, record, estimate), id, effect: Effect::Ends })
    }

    /// Hands each ended run to the observer. One it panics on does not keep the others from it.
    async fn report(&self, ctx: &Ctx, runs: impl IntoIterator<Item = Raw>) {
        let observer =
            self.observer.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(Weak::upgrade);
        let Some(observer) = observer else { return };
        for run in runs {
            if let Ok(run) = cstore::decode::<Run>(&run) {
                let _ = AssertUnwindSafe(observer.run_ended(ctx, &run)).catch_unwind().await;
            }
        }
    }
}

fn has_ended(run: &Object) -> bool {
    let status = run.string("status").and_then(|status| RunStatus::parse(status.to_str()?));
    status.is_some_and(run_ended)
}

fn estimate_object(estimate: RunCostEstimate) -> Value {
    let prices = Object::new()
        .with("inputPerMillion", estimate.prices.input_per_million)
        .with("cachedInputPerMillion", estimate.prices.cached_input_per_million)
        .with("outputPerMillion", estimate.prices.output_per_million)
        .with("runtimePerHour", estimate.prices.runtime_per_hour);
    Object::new().with("usd", estimate.usd).with("prices", prices).with("at", estimate.at).into()
}

/// The run's record with this estimate, or without one; the bytes it was given when that changes nothing.
fn with_estimate(mut run: Object, record: Raw, estimate: Option<Value>) -> Raw {
    let unchanged = match (run.get(COST_ESTIMATE), &estimate) {
        (None, None) => true,
        (Some(current), Some(estimate)) => current.to_json() == estimate.to_json(),
        _ => false,
    };
    if unchanged {
        return record;
    }
    match estimate {
        Some(estimate) => {
            run.set(COST_ESTIMATE, estimate);
        }
        None => {
            run.delete(COST_ESTIMATE);
        }
    }
    run.to_json().into()
}

/// The runs a transaction ended, in the order it ended them, each as its last write in the transaction left it. A
/// context carries it from the outermost transaction opened through a context's store.
#[derive(Clone, Default)]
struct PendingEnds(Arc<Mutex<IndexMap<String, Raw>>>);

impl PendingEnds {
    /// Follows one write of a run: an end adds it, a later write of a run that stays ended replaces what is reported of
    /// it, and one that leaves it not ended any more takes it out.
    fn wrote(&self, id: String, stored: &Raw, effect: Effect) {
        let mut runs = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match effect {
            Effect::StaysEnded if !runs.contains_key(&id) => {}
            Effect::Ends | Effect::StaysEnded => {
                runs.insert(id, stored.clone());
            }
            Effect::NotEnded => {
                runs.shift_remove(&id);
            }
        }
    }

    fn into_runs(self) -> Vec<Raw> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_values().collect()
    }
}

/// A store whose run writes keep the rule of this module.
pub struct RunEndStore {
    pub store: Arc<dyn StateStore>,
    pub run_ends: Arc<RunEnds>,
}

#[async_trait]
impl StateStore for RunEndStore {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        if kind != Kind::Runs {
            return self.store.put(ctx, kind, value, expected).await;
        }
        let write = self.run_ends.frozen(ctx, &*self.store, value).await?;
        let stored = self.store.put(ctx, kind, write.record, expected).await?;
        if let Some(pending) = ctx.value::<PendingEnds>() {
            pending.wrote(write.id, &stored, write.effect);
        } else if write.effect == Effect::Ends {
            // The transaction was opened outside a context's store: its commit is not seen here.
            self.run_ends.report(ctx, [stored.clone()]).await;
        }
        Ok(stored)
    }
}

impl Transactions for RunEndStore {
    /// The outermost transaction reports the runs it ended once it committed: those of the attempt that did.
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        if ctx.value::<PendingEnds>().is_some() {
            return self.store.atomic_dyn(ctx, operation);
        }
        Box::pin(async move {
            let ended = atomic(&*self.store, ctx, |ctx| async move {
                let pending = PendingEnds::default();
                operation(ctx.with_value(pending.clone())).await?;
                Ok(pending.into_runs())
            });
            let ended = ended.await?;
            self.run_ends.report(ctx, ended).await;
            Ok(())
        })
    }
}
