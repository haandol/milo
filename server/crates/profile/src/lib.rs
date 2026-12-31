//! The profiles of a project and the baselines they rest on.
//!
//! - What every profile candidate has to satisfy: [`ensure_candidate_content`], [`ensure_no_extensions`],
//!   [`validated_workflow`]; [`profile_content`] is what a new candidate starts from.
//! - Whether the evidence a profile's workflow references still holds: [`workflow_source`] reads it before a
//!   transaction, [`ensure_workflow_compatible`] checks it again inside one.
//! - [`Baselines`] adopts and renews reviewed baselines and business models.
//! - [`FactoryDefinitions`] observes `MILO.md` on each default branch and turns it into a profile candidate. The factory
//!   loop's own definition shares its reads and records ([`SharedReads`], [`save_definition_record`]).
//! - [`FactoryDrafts`] keeps the draft of a repository without `MILO.md`; [`factory_verification_plan`] and
//!   [`accepted_factory_verification`] are what a baseline run verifies of a definition and what its candidate records.
//!
//! The rules of features that build on this one are asked through ports: [`DefinitionProjects`], [`PullRefresher`],
//! [`LoopObserver`], [`ReconfirmMeaning`] and [`KeepHook`]. Functions that read the provider never run inside a
//! transaction, and every write checks again what they saw.

mod baselines;
mod candidates;
mod content;
mod definition_records;
mod definitions;
mod drafts;
mod milo_merges;
mod model_references;
mod ontology_adoption;
mod repository;
mod verification;
mod workflow;

pub use baselines::{Baselines, ReconfirmMeaning, ensure_independent_adoption};
pub use candidates::validated_workflow;
pub use content::{
    EXTENSIONS_REFUSED_REASON, ExtensionsRefused, ensure_candidate_content, ensure_no_extensions, profile_content,
};
pub use definition_records::{
    DefinitionTarget, Observation, SharedReads, factory_definition_record_id, factory_loop_record_id,
    kept_operations, operations_object, save_definition_record,
};
pub use definitions::{
    DefinitionProjects, FactoryDefinitions, HeldDefinition, LoopObserver, PullRefresher, RecordProposal,
};
pub use drafts::{
    DraftRejected, FACTORY_DRAFT_MAX, FactoryDrafts, SECRET_DRAFT_PROBLEM, factory_draft_at, factory_draft_id,
};
pub use ontology_adoption::OntologyAdoption;
pub use verification::{
    AcceptedVerification, DRAFT_UNVERIFIED, KeepHook, PlannedVerification, REPOSITORY_UNVERIFIED, VerificationPlan,
    accepted_factory_verification, factory_verification_plan, same_check,
};
pub use workflow::{ensure_workflow_compatible, stale_workflow_references, unassigned_boundaries, workflow_source};
