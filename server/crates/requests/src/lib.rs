//! Change requests: how they are recorded and answered, how their decisions are reviewed and revised, and the rules
//! that decide whether what was analysed and decided still carries their work.
//!
//! - [`Requests`] records requests entered directly and their answers, and reviews and revises decisions.
//! - The premises of an analysis: [`changed_premises`], [`successor_revision`] and what follows when one changed
//!   ([`require_premise_confirmation`], [`require_meaning_reconfirmation`], [`passed_ticket_work`]).
//! - The scope of a decision: [`relevant_decision_basis`], [`decision_contract`] and [`assert_decision_scope`].
//! - The split of a request into subtasks and the work discovered beside it: [`decompose`], [`settle_splits`],
//!   [`decomposition_refusal`] and [`ProjectWork`].
//! - The business model analysis waits for: [`model_reevaluation`], [`analysis_hold`] and [`model_ready`].
//!
//! The rules of tickets and of approvals belong to other features and are asked through [`TicketReviews`] and
//! [`Approvals`]. A function that writes says whether it runs in the caller's transaction; it then gets that
//! transaction's `Ctx`.

mod adoptions;
mod business_model;
mod canary;
mod contract;
mod contract_json;
mod decision_basis;
mod decision_reviews;
mod decision_revisions;
mod decision_scope;
mod decomposition;
mod discoveries;
mod input;
mod meaning;
mod new_requests;
mod order;
mod ports;
mod premises;
mod project_work;
mod redrafts;
mod requests;
mod review_retries;
mod revisions;
mod split_ends;

#[cfg(test)]
mod decomposition_tests;

pub use adoptions::{
    AdoptionReference, adoption_prerequisite_object, decision_adoptions, decision_adoptions_ready,
};
pub use business_model::{
    AnalysisHold, Reevaluation, analysis_hold, latest_adoption, model_ready, model_reevaluation,
    renewable_relocation, run_finished,
};
pub use canary::{CanaryInput, end_work};
pub use contract::{Contract, assert_preserved_decision_criteria, decision_contract, preserve_decision_criteria};
pub use decision_basis::relevant_decision_basis;
pub use decision_scope::{assert_decision_scope, decision_coverage_complete};
pub use decomposition::{decompose, decomposition_refusal};
pub use discoveries::discover_pre_existing;
pub use meaning::require_meaning_reconfirmation;
pub use ports::{Approvals, TicketReviews};
pub use premises::{
    ChangedPremise, EARLIER_ANALYSIS, PassedTicketWork, changed_premises, delivered_under_current_analysis,
    passed_ticket_premises, passed_ticket_work, require_confirmation_of, require_premise_confirmation,
};
pub use project_work::{ProjectRecords, ProjectWork};
pub use redrafts::{is_returned, pending_redraft, record_refused_redraft, redraft_target, redrafts};
pub use requests::Requests;
pub use review_retries::{outdated_analysis, retried_review, review_retry_due};
pub use revisions::{
    is_held, parent_revision_replaced, parent_revision_unconfirmed, replaced_revisions, successor_revision,
    wants_no_change,
};
pub use split_ends::{EndedSplit, cancellation_requested, end_split_from, settle_splits, split_from};
