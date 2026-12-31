//! A canonical table of its own for each test on the local DynamoDB, and a direct view of it: what another release or
//! an outside hand left in the table, and what the store holds, without the store's transactions and record contract.
//! Only tests depend on it.
//!
//! A test begins with `let Some(table) = storetest::Table::create().await else { return };`: without a local DynamoDB
//! there is no table and the test is skipped. The table is deleted when it is dropped. A failure of the local
//! DynamoDB is a panic.

mod local;
mod records;
mod table;

#[cfg(test)]
mod local_tests;

pub use local::endpoint;
pub use records::{Audit, Document, Secret, State, Token, in_project, of};
pub use table::Table;
