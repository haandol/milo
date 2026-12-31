//! The canonical store, one DynamoDB table: entity documents with their revision history, the project audit log,
//! sealed credentials, session tokens and controller leases.
//!
//! Entity bodies are JSON the caller encodes ([`jsjson::Raw`]); the store adds the revision, stores the bytes it was
//! given and returns them as stored. With a record contract ([`Options::records`]), as an installation's store has, it
//! writes only a body the contract accepts whole and returns each body without the members the contract does not
//! know, so a release reads, and rewrites without them, the records the next release wrote.
//!
//! Every write runs in a transaction ([`atomic`]). It begins on the installation's epoch, keeps its writes until the
//! end, shows them to its own reads, and commits them together on the condition that the epoch has not moved,
//! advancing it; so concurrent writers of different records still serialize. A transaction that loses to another is
//! retried a fixed number of times, after a randomized backoff so writers that lost to each other do not retry in
//! step, and then fails with a conflict. More writes than one DynamoDB transaction holds are first recorded as a
//! pending commit, which one conditional write decides and the next transaction finishes if this process cannot.

mod audit;
mod body;
mod changes;
mod codec;
mod commit;
mod documents;
mod items;
mod kind;
mod leases;
mod secrets;
mod steps;
mod store;
mod tokens;
mod transaction;

#[cfg(test)]
mod body_tests;
#[cfg(test)]
mod codec_tests;
#[cfg(test)]
mod transaction_tests;

pub use audit::AuditEntry;
pub use changes::{Changes, with_changes};
pub use codec::{Credential, Redactor};
pub use documents::{BodyBlob, CanonicalBlobs, INLINE_BODY_BYTES, PAGE_SIZE, REVISION_PAGE_SIZE};
pub use kind::Kind;
pub use leases::Lease;
pub use steps::{check_step, outside_step, within_narrower_step, within_step};
pub use store::{Guard, Options, Records, Store, guard};
pub use transaction::{Boxed, Transactions, atomic};
