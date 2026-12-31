//! A table whose reads fail when a test says so.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::{Result, bail};
use ctx::Ctx;
use store::{Options, Records, Store};
use storetest::Table;
use table::{Action, Database, Item, Key, Page, Query, Update};

/// The table, of which the next read of one partition can fail.
pub struct Faults {
    database: Arc<dyn Database>,
    failing: Mutex<Option<&'static str>>,
}

impl Faults {
    /// A store on the table through these faults.
    pub fn store(table: &Table) -> (Arc<Store>, Arc<Faults>) {
        let faults = Arc::new(Faults { database: table.database(), failing: Mutex::default() });
        let options = Options {
            database: faults.clone(),
            encryption_key: apitest::KEY.to_owned(),
            blobs: None,
            records: Some(Records { known: cstore::known, check: cstore::check }),
        };
        (Arc::new(Store::new(options).unwrap()), faults)
    }

    /// Makes the next read of a partition of this kind fail.
    pub fn fail_next(&self, partition: &'static str) {
        *self.failing.lock().unwrap() = Some(partition);
    }

    /// Whether the read that was to fail has done so.
    pub fn failed(&self) -> bool {
        self.failing.lock().unwrap().is_none()
    }

    fn read(&self, partition: &str) -> Result<()> {
        if self.failing.lock().unwrap().take_if(|failing| partition.starts_with(*failing)).is_some() {
            bail!("the table is out of reach: store-sentinel");
        }
        Ok(())
    }
}

#[async_trait]
impl Database for Faults {
    async fn get(&self, ctx: &Ctx, key: &Key) -> Result<Option<Item>> {
        self.read(&key.partition)?;
        self.database.get(ctx, key).await
    }

    async fn query(&self, ctx: &Ctx, query: &Query) -> Result<Page> {
        self.read(&query.partition)?;
        self.database.query(ctx, query).await
    }

    async fn update(&self, ctx: &Ctx, update: Update) -> Result<()> {
        self.database.update(ctx, update).await
    }

    async fn transact(&self, ctx: &Ctx, actions: Vec<Action>) -> Result<()> {
        self.database.transact(ctx, actions).await
    }
}
