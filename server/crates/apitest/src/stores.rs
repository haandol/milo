//! The canonical stores of a test's table.

use std::sync::Arc;

use store::{Options, Records, Store};
use storetest::Table;

/// The data key of the test stores.
pub const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

/// A canonical store that reads and writes records through the record contract, as an installation's store does.
pub fn store(table: &Table) -> Arc<Store> {
    open(table, Some(Records { known: cstore::known, check: cstore::check }))
}

/// A canonical store without the record contract: it writes a recorded state's records as that state holds them,
/// conforming or not, and reads them back as the table holds them, with members this release does not know.
pub fn recorded(table: &Table) -> Arc<Store> {
    open(table, None)
}

fn open(table: &Table, records: Option<Records>) -> Arc<Store> {
    let options = Options { database: table.database(), encryption_key: KEY.to_owned(), blobs: None, records };
    Arc::new(Store::new(options).expect("the test key is a data key"))
}
