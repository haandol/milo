//! How much human review a Milo pull request needs before it is merged. A tier is synthesized from the control
//! service's own facts of the actual diff and the review task's validated output under the active rubric. Rubrics are
//! read strictly, and repository paths are classified into the fixed categories that always make a pull request high.
//! The rules on paths, runs and checks it shares with other crates are the `domain` crate's.
//!
//! A tier is never itself an approval. Nothing here does I/O.

mod categories;
mod judge;
mod lanes;
mod perspectives;
mod rubric;
mod tiers;
mod weakening;

pub use categories::*;
pub use judge::*;
pub use perspectives::gap_name;
pub use rubric::*;
pub use tiers::*;
