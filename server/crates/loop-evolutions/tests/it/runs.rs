//! The other features as the recorded calls met them: the runs service here, the delivery with the improvement batches.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

use async_trait::async_trait;
use base::{Result, err};
use cstore::{Run, TaskKind};
use ctx::Ctx;
use domain::Code;
use jsjson::{Object, Value, obj};
use loop_records::{ReviewWork, Runs};
use records::Entry;
use replaytest::RecordedAudit;
use serde::Deserialize;
use store::{Kind, Store, atomic};

use crate::recording::RECORDING;

/// One call of another feature: its answer or failure, and the records and audit entries it wrote.
#[derive(Clone, Deserialize)]
pub struct HookCall {
    hook: String,
    args: Object,
    #[serde(default)]
    answer: Value,
    /// The code of the public failure, or `thrown` for any other error.
    failure: Option<String>,
    writes: Vec<HookWrite>,
    audits: Vec<RecordedAudit>,
}

/// The kind and the index of a record that the feature wrote.
#[derive(Clone, Deserialize)]
struct HookWrite {
    kind: String,
    record: usize,
}

/// The other features, which answer or fail the calls of one recorded call as they did, in order, and write what they
/// wrote. It panics when they are called in another way.
pub struct RecordedHooks {
    calls: Vec<HookCall>,
    made: AtomicUsize,
    pub store: Arc<Store>,
}

impl RecordedHooks {
    pub fn new(calls: Vec<HookCall>, store: Arc<Store>) -> RecordedHooks {
        RecordedHooks { calls, made: AtomicUsize::new(0), store }
    }

    /// Whether every recorded call was made again.
    pub fn assert_all_made(&self) {
        assert_eq!(self.made.load(SeqCst), self.calls.len(), "calls of the other features");
    }

    /// Answers the call `hook` as it was recorded.
    pub async fn answer(&self, ctx: &Ctx, hook: &str, args: Object) -> Result<&Value> {
        let call = self.calls.get(self.made.fetch_add(1, SeqCst));
        let call = call.unwrap_or_else(|| panic!("an extra {hook} call: {}", args.to_json()));
        assert_eq!((hook, args.to_json()), (&*call.hook, call.args.to_json()));
        self.write(ctx, call).await?;
        match call.failure.as_deref() {
            None => Ok(&call.answer),
            Some("thrown") => Err(err!("the {hook} call failed")),
            Some(code) => Err(Code::parse(code).expect("a recorded failure's code").error()),
        }
    }

    /// Writes each record at its recorded revision, and the audit entries.
    async fn write(&self, ctx: &Ctx, call: &HookCall) -> Result<()> {
        let store = &*self.store;
        atomic(store, ctx, |ctx| async move {
            for write in &call.writes {
                let kind = Kind::parse(&write.kind).expect("a kind");
                let record = RECORDING.calls.record(write.record);
                let revision = record.number("revision").expect("a revision") as i64;
                let current = store.get(&ctx, kind, &record.text("id")).await?;
                let current = current.and_then(|current| current.object()?.number("revision"));
                for expected in current.unwrap_or_default() as i64..revision {
                    store.put(&ctx, kind, record.to_json().into(), expected).await?;
                }
            }
            for audit in &call.audits {
                let RecordedAudit { project_id, actor_id, action, target_id, at } = audit;
                store.audit(&ctx, project_id, actor_id, action, target_id, *at)?;
            }
            Ok(())
        })
        .await
    }
}

#[async_trait]
impl Runs for RecordedHooks {
    async fn enqueue(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        kind: TaskKind,
        request_id: Option<&str>,
        review: ReviewWork,
    ) -> Result<Entry<Run>> {
        let args = obj! {
            "actor" => actor_id,
            "projectId" => project_id,
            "kind" => kind.as_str(),
            "requestId" => Value::or_null(request_id),
            "options" => obj! { "reviewId" => review.review_id, "reviewRevision" => review.review_revision },
        };
        Entry::read(self.answer(ctx, "runs.enqueue", args).await?.to_json().into())
    }

    async fn cancel(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        run_id: &str,
        revision: f64,
    ) -> Result<Entry<Run>> {
        let args = obj! { "actor" => actor_id, "projectId" => project_id, "id" => run_id, "revision" => revision };
        Entry::read(self.answer(ctx, "runs.cancel", args).await?.to_json().into())
    }
}
