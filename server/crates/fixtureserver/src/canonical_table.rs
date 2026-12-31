//! The canonical table of one fixture.

#[cfg(test)]
#[path = "canonical_table_tests.rs"]
mod canonical_table_tests;

use std::sync::Arc;
use std::time::Duration;

use base::{Result, bail};
use ctx::Ctx;
use store::{Options, Records, Store};
use table::{Client, DynamoDb};

/// The data key of the fixture's store.
const DATA_KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

/// The host of the test DynamoDB in Compose, which a delivery flow reaches from the container beside it.
const COMPOSE_HOST: &str = "dynamodb-test";

/// How long the end of a fixture waits for its table to be deleted.
const DELETION: Duration = Duration::from_secs(10);

/// A fresh table of the test DynamoDB, which its fixture deletes when it ends.
pub struct CanonicalTable {
    client: Client,
    name: String,
}

impl CanonicalTable {
    /// Creates it in the DynamoDB at `endpoint`, which must be this machine's or, for a flow, Compose's: a fixture never
    /// makes or deletes a table of an account.
    pub async fn create(ctx: &Ctx, endpoint: &str, is_flow: bool) -> Result<CanonicalTable> {
        let url = uri::parse(endpoint)?;
        let host = url.hostname();
        let is_test = matches!(&*host, "127.0.0.1" | "localhost" | "::1") || (is_flow && host == COMPOSE_HOST);
        if !is_test {
            bail!("the fixture accepts a loopback test DynamoDB only");
        }
        let mut suffix = [0; 16];
        getrandom::fill(&mut suffix)?;
        let table = CanonicalTable {
            client: table::local_client(endpoint, "us-east-1"),
            name: format!("milo-fixture-{}", hex::encode(suffix)),
        };
        if let Err(error) = table::create(ctx, &table.client, &table.name).await {
            // It may be there: the call that made it can have ended without its answer.
            table.delete().await;
            return Err(error);
        }
        Ok(table)
    }

    pub fn store(&self) -> Result<Arc<Store>> {
        let store = Store::new(Options {
            database: Arc::new(DynamoDb::new(self.client.clone(), &*self.name)?),
            encryption_key: DATA_KEY.to_owned(),
            blobs: None,
            records: Some(Records { known: cstore::known, check: cstore::check }),
        })?;
        Ok(Arc::new(store))
    }

    /// Deletes it; one that cannot be deleted soon stays behind.
    pub async fn delete(self) {
        let deleting = self.client.delete_table().table_name(self.name).send();
        let _ = Ctx::background().with_timeout(DELETION).run(deleting).await;
    }
}
