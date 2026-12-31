//! A project's harness baseline: how two source trees differ as Milo writes changes, whether a tree is exactly a source
//! plus changes, what text a path has after changes, which registered checks the harness guidance does not tell a
//! worker how to run, which documents the baseline's reviewer sees and which decisions are Accepted. The product
//! evaluation of review tiers is here too.

mod decisions;
mod evaluation;
mod guidance;
mod trees;

pub use decisions::accepted_decision_paths;
pub use evaluation::*;
pub use guidance::*;
pub use trees::*;
