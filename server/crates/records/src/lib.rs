//! Reads and writes the records of the canonical store, and holds the small helpers over their JSON that the features
//! share.
//!
//! A record has two sides. The rules read its contract value; a write starts from its JSON object, never from the value,
//! which is lossy: an existing member keeps its place, a new one is appended, and what the contract's type cannot hold
//! stays as it was stored.
//!
//! ```ignore
//! let run = records::required::<Run>(ctx, store, id).await?;
//! let next = run.object().clone().with("status", "queued").with("updatedAt", now);
//! let run = records::put::<Run>(ctx, store, next, run.value.revision).await?;
//! ```
//!
//! [`input`] checks the JSON a caller sends before anything is made of it.

mod entry;
pub mod input;
mod values;

pub use entry::{Entry, listed, listed_objects, object, put, required, stored, stored_object};
pub use values::{same, string_list, unique};
