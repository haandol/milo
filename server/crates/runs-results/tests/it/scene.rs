//! A recorded acceptance on a store of its own, and stores that fail or see its writes.

use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::Document as Contract;
use ctx::Ctx;
use jsjson::{Object, Raw};
use platform::{Context, Dependencies, StateStore};
use projects::DecisionApprovals;
use replaytest::{Case, Records, World};
use requests::relevant_decision_basis;
use runs_results::CandidateResults;
use store::{Boxed, Kind, Transactions};
use storetest::{Document, State};

use crate::recording::{RECORDING, snapshot};
use crate::tracker::Github;

/// The records and credentials a recorded call began with, and the results over them at the call's time.
pub struct Scene {
    pub world: World,
    pub results: CandidateResults,
}

impl Scene {
    /// None skips the test.
    pub async fn start(case: &Case) -> Option<Scene> {
        Scene::edited(case, |_, _| {}).await
    }

    /// The same after `edit` changed the records, each at the revision it has.
    pub async fn edited(case: &Case, edit: impl FnMut(Kind, &mut Object)) -> Option<Scene> {
        let world = World::start(&RECORDING, case, |all| all).await?;
        edit_records(&world, case, edit).await;
        let results = results_over(world.store.clone(), case);
        Some(Scene { world, results })
    }

    pub async fn make(&self, case: &Case) -> Result<()> {
        make(&self.world.ctx, &self.results, case).await
    }

    pub async fn records(&self) -> Records {
        self.world.records(&RECORDING.kinds).await
    }

    /// The records of the type's kind.
    pub async fn listed<T: Contract>(&self) -> Vec<T> {
        records::listed::<T>(&self.world.ctx, &*self.world.store, None)
            .await
            .expect("the store's records")
            .into_iter()
            .map(|entry| entry.value)
            .collect()
    }

    /// The call's run as the store holds it.
    pub async fn run(&self, case: &Case) -> Object {
        self.records().await.object(Kind::Runs, &case.args.text("id"))
    }

    /// Requires that the store holds these records and no audit entry.
    pub async fn assert_holds(&self, records: &Records) {
        let differences = self.records().await.differences(records, &RECORDING.kinds);
        assert!(differences.is_empty(), "{}", differences.join("\n"));
        assert_eq!(self.world.audits().await, Vec::<String>::new());
    }
}

/// Changes the records the call began with, each at the revision it has.
pub async fn edit_records(world: &World, case: &Case, mut edit: impl FnMut(Kind, &mut Object)) {
    let mut documents = Vec::new();
    for (kind, mut record) in RECORDING.records(case.before).all() {
        let recorded = record.to_json();
        edit(kind, &mut record);
        let edited = record.to_json();
        if edited != recorded {
            let revision = record.number("revision").expect("the record's revision") as i64;
            documents.push(Document::new(kind, record.text("id"), record.text("projectId"), revision, edited));
        }
    }
    world.table.seed(&State { documents, ..State::default() }).await;
}

/// The results over the store at the call's time, as a server process holds them.
pub fn results_over(store: Arc<dyn StateStore>, case: &Case) -> CandidateResults {
    let now = case.now;
    let context = Context::new(Dependencies {
        events: Some(Arc::new(Github)),
        decision_basis: Some(Arc::new(relevant_decision_basis)),
        clock: Arc::new(move || now),
        ..Dependencies::new(store)
    });
    let context = Arc::new(context.expect("a context"));
    CandidateResults::new(context.clone(), Arc::new(DecisionApprovals::new(context)))
}

/// Makes the recorded call.
pub async fn make(ctx: &Ctx, results: &CandidateResults, case: &Case) -> Result<()> {
    let id = case.args.text("id");
    let argument = |name: &str| case.args.object(name).unwrap_or_else(|| panic!("the call has no {name}"));
    let result = argument("result");
    match &*case.call {
        "accept" => {
            let is_partial = case.args.truthy("partial");
            results.accept(ctx, &id, argument("candidate"), result, &snapshot(case), is_partial).await
        }
        "acceptPlan" => results.accept_plan(ctx, &id, result).await,
        "acceptEvaluation" => results.accept_evaluation(ctx, &id, result, &snapshot(case)).await,
        call => panic!("an unknown call {call}"),
    }
}

/// A store that does `before` ahead of each write, which fails with it.
pub struct Watched<F> {
    pub store: Arc<dyn StateStore>,
    pub before: F,
}

#[async_trait]
impl<F: Fn(Kind) -> Boxed<'static, Result<()>> + Send + Sync> StateStore for Watched<F> {
    fn inner(&self) -> &dyn StateStore {
        &*self.store
    }

    async fn put(&self, ctx: &Ctx, kind: Kind, value: Raw, expected: i64) -> Result<Raw> {
        (self.before)(kind).await?;
        self.store.put(ctx, kind, value, expected).await
    }
}

impl<F: Fn(Kind) -> Boxed<'static, Result<()>> + Send + Sync> Transactions for Watched<F> {
    fn atomic_dyn<'a>(
        &'a self,
        ctx: &'a Ctx,
        operation: &'a (dyn Fn(Ctx) -> Boxed<'a, Result<()>> + Send + Sync),
    ) -> Boxed<'a, Result<()>> {
        self.store.atomic_dyn(ctx, operation)
    }
}
