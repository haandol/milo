//! The business meaning of a piece of work, judged against the fixed source: whether a citation binds a claim to the
//! exact repository bytes, whether an ontology's business model can be reviewed, when two ontologies state the same
//! meaning, and whether a work scope connects every affected business boundary, rule, step, handoff and scenario to
//! evidenced work.
//!
//! The answers are problems people read, in the order the rules find them. They grant no authority.

mod behavior;
mod evidence;
mod meaning;
mod model;
mod problems;
mod statement;
mod units;

pub use behavior::*;
pub use evidence::{
    Citation, MAPPING_PATH, has_accepted_contract_evidence, snapshot_files_by_path, valid_evidence,
};
pub use meaning::*;
pub use model::{
    business_model_problems, concept_evidence_problems, conflicting_meaning, unresolved_business_contracts,
};
pub use problems::*;
pub use statement::{proposed_context_ids, stated_element_ids};
