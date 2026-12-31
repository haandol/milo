//! The execution records of the canonical store. They are how one process knows what another one started.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::RuntimeExecution;
use ctx::Ctx;
use domain::{Code, contended, ensure};
use jsjson::{Object, Raw, obj};
use ports::{StartRefused, StepCallbacks};
use store::{Kind, Store, Transactions, atomic, outside_step};

use crate::failures::public_code;
use crate::runner::Clock;

/// The part of the canonical store the runner keeps its records in.
#[async_trait]
pub trait ExecutionStore: Transactions {
    async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>>;
    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>>;
    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw>;
}

#[async_trait]
impl ExecutionStore for Store {
    async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
        Store::get(self, ctx, kind, id).await
    }

    async fn list(&self, ctx: &Ctx, kind: Kind, project: Option<&str>) -> Result<Vec<Raw>> {
        Store::list(self, ctx, kind, project).await
    }

    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        Store::put(self, ctx, kind, value, expected).await
    }
}

const EXECUTIONS: Kind = Kind::RuntimeExecutions;

/// Reads and writes execution records. A write goes through even once the call that caused it ended: it records what
/// happened.
#[derive(Clone)]
pub struct Records {
    pub store: Arc<dyn ExecutionStore>,
    pub now: Clock,
}

fn read(raw: &Raw) -> Result<RuntimeExecution> {
    Ok(cstore::decode(raw)?)
}

/// Whether both are records of one execution: the same job, for the same actor and run, on the same target.
fn is_same_execution(a: &RuntimeExecution, b: &RuntimeExecution) -> bool {
    a.kind == b.kind
        && [&a.project_id, &a.actor_id, &a.runtime_arn, &a.qualifier, &a.image_revision, &a.session_id]
            == [&b.project_id, &b.actor_id, &b.runtime_arn, &b.qualifier, &b.image_revision, &b.session_id]
        && [&a.input_key, &a.input_digest, &a.output_key] == [&b.input_key, &b.input_digest, &b.output_key]
        && a.run_id == b.run_id
}

impl Records {
    /// Every execution record, or a project's.
    pub async fn list(&self, ctx: &Ctx, project: Option<&str>) -> Result<Vec<RuntimeExecution>> {
        self.store.list(ctx, EXECUTIONS, project).await?.iter().map(read).collect()
    }

    pub async fn find(&self, ctx: &Ctx, id: &str) -> Result<Option<RuntimeExecution>> {
        self.store.get(ctx, EXECUTIONS, id).await?.as_ref().map(read).transpose()
    }

    /// Records a new execution, before anything of it is sent.
    pub async fn create(&self, ctx: &Ctx, record: Object) -> Result<RuntimeExecution> {
        let record = &Raw::from(record.to_json());
        atomic(&*self.store, &ctx.without_cancel(), |ctx| async move {
            read(&self.store.put(&ctx, EXECUTIONS, record.clone(), 0).await?)
        })
        .await
    }

    /// Records changes on the execution's current record, each member in its place. The adapter's own observation of an
    /// execution is recorded whichever conductor's step made it: refusing it would read as a failed execution and stop
    /// work the current conductor follows.
    pub async fn save(&self, ctx: &Ctx, record: &RuntimeExecution, changes: Object) -> Result<RuntimeExecution> {
        let changes = &changes;
        atomic(&*self.store, &outside_step(&ctx.without_cancel()), |ctx| async move {
            let stored = self.store.get(&ctx, EXECUTIONS, &record.id).await?.ok_or(Code::NotFound)?;
            let current = read(&stored)?;
            ensure(is_same_execution(&current, record), Code::Conflict)?;
            let current_body = stored.object().ok_or(Code::InternalError)?;
            self.write(&ctx, current_body, current.revision, changes).await
        })
        .await
    }

    /// Records the call's own execution, which [`Records::create`] recorded as prepared, as sent, and is the only way a
    /// recorded execution becomes sent. The write is conditional on the record being still the prepared one, and it
    /// runs under the caller's step check (it is no adapter observation): a later step that settled the record as never
    /// started, a step that is no longer the run's current one, or a run that no longer waits for the execution
    /// ([`StepCallbacks::sending`]) refuses it with [`StartRefused`], and the start is then never sent.
    pub async fn mark_sent(
        &self,
        ctx: &Ctx,
        record: &RuntimeExecution,
        step: Option<&dyn StepCallbacks>,
    ) -> Result<RuntimeExecution> {
        let sent = atomic(&*self.store, &ctx.without_cancel(), |ctx| async move {
            let prepared = self.prepared(&ctx, record).await?.ok_or(StartRefused)?;
            if let Some(step) = step {
                step.sending(&ctx, &record.id).await.map_err(|_| StartRefused)?;
            }
            self.write(&ctx, prepared, record.revision, &obj! { "state" => "sent" }).await
        })
        .await;
        sent.map_err(|error| {
            // A write lost to contention refused nothing: the call ends before the start and a later step begins again.
            let is_refused =
                !contended(&error) && (error.has::<StartRefused>() || public_code(&error) == Some(Code::Conflict));
            if is_refused { StartRefused.into() } else { error }
        })
    }

    /// Settles an execution that was never sent as finished without having run, but only while it is still the prepared
    /// record that was read: one its own call has marked sent meanwhile is left as it is. Answers whether it was settled.
    pub async fn close_unsent(&self, ctx: &Ctx, record: &RuntimeExecution) -> Result<bool> {
        let changes = &obj! { "state" => "finished", "terminated" => true, "activeMs" => 0 };
        atomic(&*self.store, &outside_step(&ctx.without_cancel()), |ctx| async move {
            let Some(prepared) = self.prepared(&ctx, record).await? else { return Ok(false) };
            self.write(&ctx, prepared, record.revision, changes).await?;
            Ok(true)
        })
        .await
    }

    /// The stored body of the execution while it is still the prepared record that was read.
    async fn prepared(&self, ctx: &Ctx, record: &RuntimeExecution) -> Result<Option<Object>> {
        let Some(stored) = self.store.get(ctx, EXECUTIONS, &record.id).await? else { return Ok(None) };
        let body = stored.object().ok_or(Code::InternalError)?;
        let is_unchanged = body.string("state").is_some_and(|state| state == "prepared")
            && body.number("revision") == Some(record.revision);
        Ok(is_unchanged.then_some(body))
    }

    /// Writes the changes over the stored body as the revision after `revision`.
    async fn write(
        &self,
        ctx: &Ctx,
        mut body: Object,
        revision: f64,
        changes: &Object,
    ) -> Result<RuntimeExecution> {
        body.extend(changes.clone());
        body.set("updatedAt", (self.now)());
        read(&self.store.put(ctx, EXECUTIONS, body.to_json().into(), revision as i64).await?)
    }
}
