//! A store that holds a recorded state, and the context the services work with over it.

use std::sync::{Arc, Mutex};

use ctx::Ctx;
use futures::future::join_all;
use platform::{Context, Dependencies};
use replaytest::Records;
use store::{Credential, Kind, Store, atomic};
use storetest::{State, Table};

use crate::recording::{Before, ProjectCredential, RECORDING};

/// The kinds the recorded states hold.
pub const KINDS: [Kind; 13] = [
    Kind::Users,
    Kind::Memberships,
    Kind::Projects,
    Kind::Profiles,
    Kind::Baselines,
    Kind::Ontologies,
    Kind::Requests,
    Kind::Decisions,
    Kind::Runs,
    Kind::Pulls,
    Kind::Feedback,
    Kind::Reviews,
    Kind::Evolutions,
];

/// How many recorded calls are made at once, each on a table of its own.
const PARALLEL: usize = 8;

pub struct World {
    pub ctx: Ctx,
    /// The installation's store, which keeps the record contract.
    pub store: Arc<Store>,
    pub context: Context,
    /// Shows the records as the table holds them.
    held: Arc<Store>,
}

impl World {
    /// Makes the table hold the state alone.
    pub async fn on(table: &Table, state: &State, now: i64) -> World {
        table.replace(state).await;
        let store = apitest::store(table);
        let dependencies = Dependencies { clock: Arc::new(move || now), ..Dependencies::new(store.clone()) };
        let context = Context::new(dependencies).expect("a context");
        World { ctx: Ctx::background(), store, context, held: apitest::recorded(table) }
    }

    /// Makes the table hold a state recorded before a call, with the project's credential.
    pub async fn before(table: &Table, state: &Before) -> World {
        let world = World::on(table, &RECORDING.state(state), RECORDING.now).await;
        let ProjectCredential { id, credential } = &RECORDING.credential;
        world.save_secret(&RECORDING.project_id, id, credential).await;
        world
    }

    pub async fn save_secret(&self, project_id: &str, id: &str, credential: &Credential) {
        let store = &*self.store;
        let save = |ctx| async move { store.save_secret(&ctx, project_id, id, credential).await };
        atomic(store, &self.ctx, save).await.expect("a saved credential");
    }

    pub async fn records(&self) -> Records {
        let mut records = Records::default();
        for kind in KINDS {
            for raw in self.held.list(&self.ctx, kind, None).await.expect("the store's records") {
                let record = raw.object().expect("a stored record");
                records.insert(kind, record.text("id"), record.to_json());
            }
        }
        records
    }
}

/// Makes the recorded calls again, several at once, and answers what came out differently. None is made without a local
/// DynamoDB.
pub async fn replayed<C>(cases: &[C], replay: impl AsyncFn(&Table, &C) -> Vec<String>) -> Vec<String> {
    let waiting = Mutex::new(cases.iter());
    let next = || waiting.lock().expect("the cases").next();
    let work = async |_| {
        let mut differences = Vec::new();
        let Some(table) = Table::create().await else { return differences };
        while let Some(case) = next() {
            differences.extend(replay(&table, case).await);
        }
        differences
    };
    join_all((0..PARALLEL).map(work)).await.concat()
}
