//! What a batch makes of the `MILO.md` that its merge left on the default branch.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};

use async_trait::async_trait;
use base::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cruntime::{EEncoding, RuntimeSnapshot, RuntimeSnapshotFileKind};
use cstore::{Benchmark, Profile, Run};
use ctx::Ctx;
use domain::{Code, FACTORY_PATH, code_of};
use jsjson::Raw;
use platform::{Dependencies, StateStore};
use profile_domain::content_digest;
use records::required;
use replaytest::{Case, World, failure};
use store::{Boxed, Kind, Transactions};

use crate::races::{recompare, repeated_comparison};
use crate::recording::RECORDING;
use crate::review_rules::with_decision_basis;
use crate::services::Services;

/// The recorded comparison with the provider keeping its `MILO.md` as base64, as a text or as a binary file, and the
/// definition's text.
fn comparison_of_an_encoded_definition(kind: RuntimeSnapshotFileKind) -> (Case, String) {
    let mut case = repeated_comparison();
    let answered = case.source.iter_mut().find(|call| call.operation == "snapshot").expect("a snapshot");
    let mut snapshot: RuntimeSnapshot = jsjson::from_value(answered.answer.clone()).expect("a snapshot");
    let file = snapshot.files.iter_mut().find(|file| file.path == FACTORY_PATH).expect("a definition");
    let text = file.content.take().expect("its text");
    file.content = Some(STANDARD.encode(&text));
    (file.encoding, file.kind) = (EEncoding::Base64, kind);
    answered.answer = jsjson::to_value(&snapshot).expect("a snapshot");
    (case, text)
}

/// The comparison the batch made, None for none.
async fn compared(world: &World, case: &Case) -> Option<String> {
    let run =
        required::<Run>(&world.ctx, &*world.context.store, &case.args.text("runId")).await.expect("the batch");
    run.value.improvement.and_then(|batch| batch.benchmark_id)
}

#[tokio::test]
async fn a_merged_definition_kept_as_base64_is_compared_by_its_text_and_only_once() {
    let (mut case, text) = comparison_of_an_encoded_definition(RuntimeSnapshotFileKind::Text);
    case.source.extend(case.source.clone());
    let Some(world) = World::start(&RECORDING.calls, &case, with_decision_basis).await else { return };
    let services = Services::alone(&world);

    recompare(&services, &case, &world).await.expect("a comparison");

    let (ctx, store) = (&world.ctx, &*world.context.store);
    let compared = compared(&world, &case).await.expect("a comparison");
    let benchmark = required::<Benchmark>(ctx, store, &compared).await.expect("the comparison").value;
    let candidate = required::<Profile>(ctx, store, &benchmark.candidate.profile_id).await.expect("its profile");
    let source = candidate.value.source.get().expect("a definition").clone();
    assert_eq!(source.content_digest, Some(content_digest(&text)));

    // The same text again is no other definition.
    let again = recompare(&services, &case, &world).await.expect_err("a second comparison");
    assert_eq!(failure(&again), Code::NotReady.to_string());
}

/// A binary `MILO.md` is no definition wherever Milo reads one, so no profile it could activate is compared.
#[tokio::test]
async fn a_merged_definition_that_is_no_text_is_refused_and_not_compared() {
    let (case, _) = comparison_of_an_encoded_definition(RuntimeSnapshotFileKind::Binary);
    let Some(world) = World::start(&RECORDING.calls, &case, with_decision_basis).await else { return };
    let services = Services::alone(&world);
    let before = compared(&world, &case).await;

    let refused = recompare(&services, &case, &world).await.expect_err("a comparison");

    assert_eq!(failure(&refused), Code::InvalidInput.to_string());
    assert_eq!(compared(&world, &case).await, before);
}

/// A store whose first read of a record of the kind fails, for no public reason.
struct UnreadOnce {
    store: Arc<dyn StateStore>,
    kind: Kind,
    is_read: AtomicBool,
}

#[async_trait]
impl StateStore for UnreadOnce {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn get(&self, ctx: &Ctx, kind: Kind, id: &str) -> Result<Option<Raw>> {
        if kind == self.kind && !self.is_read.swap(true, SeqCst) {
            Err(std::io::Error::other("the table is away"))?;
        }
        self.store.get(ctx, kind, id).await
    }
}

impl Transactions for UnreadOnce {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.store.atomic_dyn(ctx, operation)
    }
}

/// Neither what the batch compared nor whether it may end is known then.
#[tokio::test]
async fn an_action_is_neither_offered_nor_withheld_while_the_store_cannot_be_read() {
    for kind in [Kind::Benchmarks, Kind::Evolutions] {
        let case = repeated_comparison();
        let unread = |dependencies: Dependencies| {
            let store = UnreadOnce { store: dependencies.store.clone(), kind, is_read: AtomicBool::new(false) };
            with_decision_basis(Dependencies { store: Arc::new(store), ..dependencies })
        };
        let Some(world) = World::start(&RECORDING.calls, &case, unread).await else { return };
        let services = Services::alone(&world);
        let (actor_id, project_id, run_id) =
            (case.actor_id(), case.args.text("projectId"), case.args.text("runId"));

        let offered = services.improvements.actions(&world.ctx, &actor_id, &project_id, &run_id).await;

        let failed = offered.expect_err(kind.as_str());
        assert_eq!(code_of(&failed), Code::InternalError, "{kind:?}");
    }
}
