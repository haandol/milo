//! The composed services on the records a recorded step started from.

use std::sync::{Arc, Mutex, PoisonError};

use cstore::{Document, User};
use jsjson::{Object, Raw};
use platform::{Dependencies, OperationsLogEntry};
use records::Entry;
use replaytest::RecordedSource;
use rules::run_cost::Prices;
use services::{Services, new_context};
use store::atomic;

use crate::ports::{Exported, Trackers};
use crate::recording::RECORDING;

pub struct World {
    pub recorded: replaytest::World,
    pub services: Services,
    pub trackers: Arc<Trackers>,
    pub exported: Arc<Exported>,
    logged: Arc<Mutex<Vec<OperationsLogEntry>>>,
}

impl World {
    /// The services at the start of the step, on a table of the test's own; None skips the test.
    pub async fn start(step: &str) -> Option<World> {
        World::priced(step, Prices::default()).await
    }

    /// The same in an installation with these prices.
    pub async fn priced(step: &str, prices: Prices) -> Option<World> {
        let case = RECORDING.step(step);
        let recorded = replaytest::World::start(&RECORDING.steps, case, |dependencies| dependencies).await?;
        let (trackers, exported) = (Arc::new(Trackers::new()), Arc::new(Exported::default()));
        let logged = Arc::default();
        let services = compose(&recorded, &trackers, &exported, &logged, prices);
        Some(World { recorded, services, trackers, exported, logged })
    }

    /// Composes the services anew over the same store, as an installation does when its prices change.
    pub fn reprice(&mut self, prices: Prices) {
        self.services = compose(&self.recorded, &self.trackers, &self.exported, &self.logged, prices);
    }

    pub fn source(&self) -> &RecordedSource {
        &self.recorded.source
    }

    pub async fn stored<T: Document>(&self, id: &str) -> Entry<T> {
        records::required(&self.recorded.ctx, &*self.recorded.store, id).await.expect("the stored record")
    }

    /// Every stored record of this kind.
    pub async fn all<T: Document>(&self) -> Vec<Entry<T>> {
        records::listed(&self.recorded.ctx, &*self.recorded.store, None).await.expect("the stored records")
    }

    /// The operator, who administers the project and requested its work.
    pub async fn operator(&self) -> User {
        self.stored(RECORDING.id("actor")).await.value
    }

    /// Changes a stored record and returns it.
    pub async fn edit<T: Document + Send>(&self, id: &str, change: impl FnOnce(Object) -> Object) -> T {
        let record = self.stored::<T>(id).await.object().clone();
        let expected = record.number("revision").expect("the revision");
        self.put(change(record), expected).await
    }

    /// Writes the record as a feature does, 0 for a new one, and returns it.
    pub async fn put<T: Document + Send>(&self, record: Object, expected: f64) -> T {
        let (store, record) = (&*self.services.context.store, &record);
        let written = atomic(store, &self.recorded.ctx, |ctx| async move {
            records::put::<T>(&ctx, store, record.clone(), expected).await
        });
        written.await.expect("the written record").value
    }

    /// The lines of the operational log with this event.
    pub fn logged(&self, event: &str) -> Vec<Object> {
        let logged = self.logged.lock().unwrap_or_else(PoisonError::into_inner);
        let lines = logged.iter().filter(|entry| entry.event == event).map(OperationsLogEntry::line);
        lines.map(|line| Raw::new(line).object().expect("a line of JSON")).collect()
    }
}

fn compose(
    recorded: &replaytest::World,
    trackers: &Arc<Trackers>,
    exported: &Arc<Exported>,
    logged: &Arc<Mutex<Vec<OperationsLogEntry>>>,
    prices: Prices,
) -> Services {
    let (time, logged) = (recorded.time.clone(), logged.clone());
    let dependencies = Dependencies {
        source: Some(recorded.source.clone()),
        events: Some(trackers.clone()),
        telemetry: exported.clone(),
        origins: recorded.context.origins.clone(),
        concurrency: recorded.context.concurrency,
        clock: Arc::new(move || time.now()),
        operations_log: Some(Arc::new(move |entry| {
            logged.lock().unwrap_or_else(PoisonError::into_inner).push(entry);
        })),
        prices,
        ..Dependencies::new(recorded.store.clone())
    };
    Services::new(new_context(dependencies).expect("a context"))
}
