//! The canonical DynamoDB table: its keys, the items kept in it, how their values are written, and the calls made to
//! it ([`Database`]). The store and the tests' direct view of the table share it.
//!
//! | partition | sort key | item |
//! |---|---|---|
//! | `doc#<kind>` | `<project>#<id>` | an entity document's current revision, listed by project |
//! | `rev#<kind>#<id>` | `<revision>` | each revision of a document; the last one is its current body |
//! | `audit#<project>` | `<sequence>` | an audit entry |
//! | `secrets#<project>` | `<id>` | a sealed credential |
//! | `secretowner#<id>` | `secretowner` | the project a credential belongs to |
//! | `token#<hash>` | `token` | a session token |
//! | `lease#<name>` | `lease` | a controller lease |
//! | `fence` | `fence` | the installation's epoch, audit sequence and pending commit |
//! | `journal#<commit>` | `<part>` | the writes of a pending commit |
//!
//! Numbers in sort keys are zero-padded ([`ordered`]), so their byte order is their order.

mod database;
mod item;
mod local;

pub use aws_sdk_dynamodb::Client;
pub use aws_sdk_dynamodb::types::AttributeValue;
pub use database::{Action, Check, Database, DynamoDb, Page, Query, Range, Refusal, Update};
pub use item::{Item, Key, document_id, flag, number, ordered, partition, text};
pub use local::{create, local_client};

/// The names of the items' attributes. An installation creates its table with the keys (packages/infra) and
/// [`create`] does locally; they are the same in every release.
pub mod name {
    pub const PARTITION_KEY: &str = "pk";
    pub const SORT_KEY: &str = "sk";

    pub const PROJECT: &str = "project";
    pub const REVISION: &str = "revision";
    pub const BODY: &str = "body";
    pub const REMOVED: &str = "removed";
    pub const ACTOR: &str = "actor";
    pub const ACTION: &str = "action";
    pub const TARGET: &str = "target";
    pub const AT: &str = "at";
    pub const SEALED: &str = "sealed";
    pub const USER: &str = "user";
    pub const EXPIRES_AT: &str = "expiresAt";
    pub const OWNER: &str = "owner";
    pub const GENERATION: &str = "generation";
    pub const EPOCH: &str = "epoch";
    pub const SEQUENCE: &str = "sequence";
    pub const PENDING: &str = "pending";
    pub const PARTS: &str = "parts";
    /// The write a journal item holds.
    pub const WRAPPED: &str = "item";
}
