//! The recorded calls of the loop's services, and a store that holds records a test changed.

use std::sync::{Arc, LazyLock};

use ctx::Ctx;
use jsjson::Object;
use replaytest::{Case, Fixture};
use store::{Kind, Store};
use storetest::{Document, State, Table};

/// Every call that was recorded of the loop's services, with the records it started from and left.
pub static CALLS: LazyLock<Fixture> =
    LazyLock::new(|| Fixture::read(include_bytes!("../../testdata/typescript-factory-loop-services.json.gz")));

/// A store over a table of the test's own.
pub struct World {
    pub ctx: Ctx,
    pub store: Arc<Store>,
    table: Table,
}

impl World {
    /// None skips the test.
    pub async fn start() -> Option<World> {
        let table = Table::create().await?;
        Some(World { ctx: Ctx::background(), store: apitest::store(&table), table })
    }

    /// Makes these the store's only records, each at its revision.
    pub async fn hold(&self, records: impl IntoIterator<Item = (Kind, Object)>) {
        let document = |(kind, record): (Kind, Object)| {
            let revision = record.number("revision").expect("a revision") as i64;
            Document::new(kind.as_str(), record.text("id"), record.text("projectId"), revision, record.to_json())
        };
        let documents = records.into_iter().map(document).collect();
        self.table.replace(&State { documents, ..State::default() }).await;
    }
}

/// The records a recorded call started from.
pub fn records_before(case: &Case) -> Vec<(Kind, Object)> {
    let records = CALLS.records(case.before);
    let of = |kind| records.objects(kind).into_iter().map(move |record| (kind, record));
    records.kinds().flat_map(of).collect()
}
