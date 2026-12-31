//! The rules of the factory loop, the loop that improves a project's software factory itself. A pattern review groups
//! the causes its reviews keep finding, and an improvement request, one batch of improvement points, changes the
//! factory definition, the harness instructions and the checks so that they stop.
//!
//! - The loop's own definition: its default, the settings it yields and the profile the loop's runs work under
//!   ([`loop_settings`], [`loop_candidate`], [`loop_profile()`]).
//! - The points: what a pattern review proposes and how each point is enforced ([`improvement_points()`],
//!   [`enforcement_of`]).
//! - The changes of a batch: what an improvement must not alter, what it enforces and what it weakens
//!   ([`improvement_changes()`], [`batch_weakening`]).
//! - Where a batch stands, and what the version it was merged into holds of it ([`state_of_batch`], [`lacks_merges`]).
//! - The tension pair either loop is measured by ([`tension_measure`]).
//! - What a bundle and a pattern refer to and leave out ([`parse_ref`], [`exclusion_reason`]).
//!
//! Nothing here does I/O.

mod definition;
mod evolution_rules;
mod improvement_batches;
mod improvement_changes;
mod improvement_enforcement;
mod improvement_points;
mod improvement_requests;
mod loop_metrics;
mod loop_profile;

pub use definition::{
    DEFAULT_DEFINITION, DEFAULT_INSTRUCTIONS, LoopCandidate, LoopSettings, active_schedule, loop_candidate,
    loop_settings, same_settings,
};
pub use evolution_rules::{
    ANALYSIS_PROSE, HELD_BY_BATCH, HELD_BY_PATTERN, HELD_FOR_ADMINISTRATOR, RecordRef, exclusion_reason, parse_ref,
    request_basis,
};
pub use improvement_batches::{
    ACTIVE_STATUSES, BATCH_DEFINITION_HELD_REASON, BatchDefinitionHeld, BatchState, COMPARISON_CLAIM_MS,
    COMPARISON_READ_MS, COMPARISON_RECORD_MS, CommitAncestry, KEPT_CASES_MAX, batch_pull, built_definition,
    changes_definition, comparison_claimed, lacks_merges, leavable_out, state_of_batch, written_definitions,
};
pub use improvement_changes::{
    ChangeEnforcement, ImprovementChanges, Weakening, batch_weakening, improvement_changes,
};
pub use improvement_enforcement::{
    EnforcementMeasure, activated_at, enforced_point, enforcement_label, enforcement_lines, enforcement_measure,
    enforcement_of, proposed_enforcement, unenforced_points,
};
pub use improvement_points::{awaiting_administrator, improvement_points};
pub use improvement_requests::{
    IMPROVEMENT_PATHS, ImprovementRequest, improvement_of, improvement_request, needs_check, point_criterion,
};
pub use loop_metrics::{
    LoopRecords, RequestEnd, TensionOptions, metric_window, request_end, tension_measure, token_limit_ended,
};
pub use loop_profile::loop_profile;
