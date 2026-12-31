//! The records of what the default branch's factory definitions were observed to hold.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use base::Result;
use connectors::source::ProbeResult;
use cruntime::RuntimeSnapshot;
use cstore::{
    FactoryAdjustment, FactoryDefinitionRecord, FactoryDefinitionRecordStatus, FactoryGoal, FactoryOperations,
    Project,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{JsString, Object, Value, obj};
use platform::{Context, hash};
use records::{Entry, put, stored};
use store::atomic;

use crate::repository::Repository;

/// The record of a project's product definition observation.
pub fn factory_definition_record_id(project_id: &str) -> String {
    hash(obj! { "factory" => project_id })[..32].to_owned()
}

/// The record of a project's factory loop definition observation, which the product observation reads before the branch
/// head on the factory loop's behalf (see [`FactoryDefinitions::observe_all`](crate::FactoryDefinitions::observe_all)).
pub fn factory_loop_record_id(project_id: &str) -> String {
    hash(obj! { "factory" => project_id, "goal" => FactoryGoal::Factory.as_str() })[..32].to_owned()
}

/// What the observations of one pass share: the source read the first one made, and the snapshots of commits, for the
/// definitions of both goals live in the same commit.
#[derive(Default)]
pub struct SharedReads {
    source: Mutex<Option<ProbeResult>>,
    snapshots: tokio::sync::Mutex<HashMap<String, Arc<RuntimeSnapshot>>>,
}

impl SharedReads {
    /// The source read an observation of the pass made; None before one.
    pub fn source(&self) -> Option<ProbeResult> {
        self.source.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Keeps the source read an observation of the pass made.
    pub fn set_source(&self, source: ProbeResult) {
        *self.source.lock().unwrap_or_else(PoisonError::into_inner) = Some(source);
    }

    /// The snapshot of a commit of the project's repository, read once for every observation of the pass: one that asks
    /// while another reads it waits for that read. A failed read is not kept.
    pub async fn snapshot(
        &self,
        ctx: &Ctx,
        context: &Context,
        project: &Project,
        sha: &str,
    ) -> Result<Arc<RuntimeSnapshot>> {
        let mut snapshots = self.snapshots.lock().await;
        if let Some(snapshot) = snapshots.get(sha) {
            return Ok(snapshot.clone());
        }
        let snapshot = Arc::new(Repository::open(ctx, context, project).await?.snapshot(ctx, sha).await?);
        snapshots.insert(sha.to_owned(), snapshot.clone());
        Ok(snapshot)
    }
}

/// The record one observation of a goal's definition writes.
#[derive(Clone, Copy)]
pub struct DefinitionTarget<'a> {
    pub project: &'a Project,
    /// The record the observation was made from; None when there was none.
    pub previous: Option<&'a Entry<FactoryDefinitionRecord>>,
    pub id: &'a str,
    pub goal: FactoryGoal,
    /// The definition's path in the repository.
    pub path: &'a str,
}

/// What one observation records of a definition, whatever its goal.
pub struct Observation<'a> {
    pub commit: &'a str,
    /// The definition file's digest; None when the commit has no such file.
    pub digest: Option<&'a str>,
    pub status: FactoryDefinitionRecordStatus,
    pub problems: &'a [String],
    /// The stored definition that holds this one, if any.
    pub profile_id: Option<&'a str>,
    /// The operational settings in effect: [`operations_object`] of the definition's, or [`kept_operations`].
    pub operations: Value,
    pub ignored: &'a [JsString],
    pub adjusted: &'a [FactoryAdjustment],
    /// What was active when it was observed.
    pub active_profile_id: Option<&'a str>,
}

impl Observation<'_> {
    /// The members the record keeps of it, in its order.
    pub fn object(&self) -> Object {
        let adjusted = self.adjusted.iter().map(|item| obj! { "key" => &item.key, "value" => item.value });
        obj! {
            "commit" => self.commit,
            "digest" => Value::or_null(self.digest),
            "status" => self.status.as_str(),
            "problems" => self.problems,
            "profileId" => Value::or_null(self.profile_id),
            "operations" => &self.operations,
            "ignored" => self.ignored,
            "adjusted" => adjusted.collect::<Value>(),
            "activeProfileId" => Value::or_null(self.active_profile_id),
        }
    }
}

/// A definition's operational settings as the record keeps them.
pub fn operations_object(operations: &FactoryOperations) -> Object {
    let by_state: Object = operations
        .max_concurrent_by_state
        .iter()
        .map(|(state, limit)| (state.as_str(), Value::from(*limit)))
        .collect();
    obj! {
        "pollIntervalMs" => Value::or_null(operations.poll_interval_ms),
        "maxConcurrent" => Value::or_null(operations.max_concurrent),
        "maxConcurrentByState" => by_state,
        "stallMs" => Value::or_null(operations.stall_ms),
        "turnTimeoutMs" => Value::or_null(operations.turn_timeout_ms),
        "readTimeoutMs" => Value::or_null(operations.read_timeout_ms),
    }
}

/// The operational settings the earlier record holds, which stay in effect while the definition is invalid; null when it
/// holds none.
pub fn kept_operations(previous: Option<&Entry<FactoryDefinitionRecord>>) -> Value {
    Value::or_null(
        previous.and_then(|previous| previous.object().get("operations")).filter(|kept| !kept.is_undefined()),
    )
}

/// Records what an observation found (the record's members besides its identity, in the order the record keeps them) on
/// the record it was made from, and answers the record as stored.
///
/// A record another observation wrote since, of a newer commit, an older one or the same, is kept as it is and this write
/// fails with `conflict`: a read that lands late never replaces a newer record, and one commit observed twice changes the
/// record once. `alongside` runs in the same transaction, after that check, and may run again.
pub async fn save_definition_record<F, Fut>(
    ctx: &Ctx,
    context: &Context,
    target: DefinitionTarget<'_>,
    observation: &Object,
    alongside: F,
) -> Result<Entry<FactoryDefinitionRecord>>
where
    F: Fn(Ctx) -> Fut + Send + Sync,
    Fut: Future<Output = Result<()>> + Send,
{
    let store = &*context.store;
    let alongside = &alongside;
    let saved = atomic(store, ctx, |ctx| async move {
        let ctx = &ctx;
        let current = stored::<FactoryDefinitionRecord>(ctx, store, target.id).await?;
        let revision = revision_of(current.as_ref());
        ensure(revision == revision_of(target.previous), Code::Conflict)?;
        alongside(ctx.clone()).await?;
        let mut record = match &current {
            Some(current) => current.object().clone(),
            None => context.entity(&target.project.id, target.id).object(),
        };
        record.set("goal", target.goal.as_str()).set("path", target.path);
        for (member, value) in observation.iter() {
            record.set(member, value);
        }
        record.set("observedAt", context.now()).set("updatedAt", context.now());
        put::<FactoryDefinitionRecord>(ctx, store, record, revision).await
    });
    saved.await
}

/// The revision of the record, 0 for none.
fn revision_of(record: Option<&Entry<FactoryDefinitionRecord>>) -> f64 {
    record.map_or(0.0, |record| record.value.revision)
}
