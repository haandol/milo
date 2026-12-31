//! What the runtime's probes last reported of its tools, as the installation's record of it.

use std::sync::PoisonError;
use std::time::Duration;

use base::Result;
use cruntime::RuntimeError;
use ctx::Ctx;
use jsjson::{Value, obj};
use ports::{CheckedReadiness, ToolReadiness};
use store::{Kind, atomic, outside_step};

use crate::records::ExecutionStore;
use crate::runner::Shared;
use crate::transport::Reply;

/// The one readiness record, which belongs to the installation.
const RECORD_ID: &str = "runtime";
const INSTALLATION: &str = "installation";

/// How long a recorded readiness stands for an unchanged report: a probe that reports the same readiness for the same
/// image within it writes nothing.
pub const READINESS_REFRESH_MS: i64 = 10 * 60 * 1000;

/// How long recording a probe may take, which never fails or holds up the work it guards.
const RECORD_TIMEOUT: Duration = Duration::from_secs(5);

/// Records what a probe reported as the installation's readiness record. The write needs no conductor step: it records
/// what a probe observed, whichever step made it.
pub async fn record_readiness(ctx: &Ctx, store: &dyn ExecutionStore, checked: &CheckedReadiness) -> Result<()> {
    atomic(store, &outside_step(ctx), |ctx| async move {
        let current = stored(&ctx, store).await?;
        let (revision, created_at) = match &current {
            Some(current) => (current.revision, current.created_at),
            None => (0.0, checked.observed_at as f64),
        };
        let tools = &checked.readiness;
        let body = obj! {
            "id" => RECORD_ID,
            "projectId" => INSTALLATION,
            "revision" => revision,
            "createdAt" => created_at,
            "updatedAt" => checked.observed_at,
            "imageRevision" => &checked.image_revision,
            "runtime" => tools.runtime,
            "codex" => Value::or_null(tools.codex.as_ref()),
            "adrWriter" => Value::or_null(tools.adr_writer.as_ref()),
            "ontologyWriter" => Value::or_null(tools.ontology_writer.as_ref()),
            "modelConfigured" => tools.model_configured,
            "observedAt" => checked.observed_at,
        }
        .to_json();
        cstore::validate(Kind::RuntimeReadiness.as_str(), body.as_bytes())?;
        store.put(&ctx, Kind::RuntimeReadiness, body.into(), revision as i64).await?;
        Ok(())
    })
    .await
}

/// The installation's readiness record when it is for the image revision; None otherwise.
pub async fn recorded_readiness(
    ctx: &Ctx,
    store: &dyn ExecutionStore,
    image_revision: &str,
) -> Result<Option<CheckedReadiness>> {
    let current = stored(ctx, store).await?.filter(|current| current.image_revision == image_revision);
    Ok(current.map(|current| CheckedReadiness {
        readiness: ToolReadiness {
            runtime: current.runtime,
            codex: current.codex,
            adr_writer: current.adr_writer,
            ontology_writer: current.ontology_writer,
            model_configured: current.model_configured,
        },
        image_revision: current.image_revision,
        observed_at: current.observed_at as i64,
    }))
}

/// Reads the record tolerantly: a member a later release added is ignored.
async fn stored(ctx: &Ctx, store: &dyn ExecutionStore) -> Result<Option<cstore::RuntimeReadiness>> {
    let raw = store.get(ctx, Kind::RuntimeReadiness, RECORD_ID).await?;
    Ok(raw.map(|raw| jsjson::decode(&raw)).transpose()?)
}

impl Shared {
    /// Records the readiness a probe of the target's revision reported, unless the same report was recorded within
    /// [`READINESS_REFRESH_MS`]. A probe refused because the session is busy observed no tools and is not recorded; a
    /// failed write is dropped.
    pub async fn record_probe(&self, ctx: &Ctx, reply: &Reply) {
        let Reply::Probe(probe) = reply else { return };
        if probe.revision != self.transport.target().revision || probe.error == Some(RuntimeError::NotReady) {
            return;
        }
        let checked = CheckedReadiness {
            readiness: probe.readiness.clone(),
            image_revision: probe.revision.clone(),
            observed_at: (self.records.now)(),
        };
        let is_known = |last: &CheckedReadiness| {
            last.image_revision == checked.image_revision
                && last.readiness == checked.readiness
                && checked.observed_at - last.observed_at < READINESS_REFRESH_MS
        };
        if self.recorded.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(is_known) {
            return;
        }
        let bounded = ctx.without_cancel().with_timeout(RECORD_TIMEOUT);
        if record_readiness(&bounded, &*self.records.store, &checked).await.is_err() {
            return;
        }
        let mut recorded = self.recorded.lock().unwrap_or_else(PoisonError::into_inner);
        if recorded.as_ref().is_none_or(|last| last.observed_at <= checked.observed_at) {
            *recorded = Some(checked);
        }
    }
}
