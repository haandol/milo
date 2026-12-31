//! The failure causes a review assigns to each finding and what each lets change: unclear requirements change the
//! analysis, decisions or scenarios; missing or wrong business knowledge changes the business model or a decision; an
//! ignored instruction, a missing environment or an inefficient procedure changes the profile only through a pattern
//! review; an inaccurate evaluation changes an evaluation case, which the administrator reviews and may archive, so it
//! makes no change candidate; an incidental or unexplained failure changes nothing.

use cstore::Cause;

/// The causes a review assigns, in the order the contract lists them.
pub const FAILURE_CAUSES: [Cause; 7] = [
    Cause::RequirementUnclear,
    Cause::KnowledgeGap,
    Cause::InstructionIgnored,
    Cause::EnvironmentGap,
    Cause::EvaluationInaccurate,
    Cause::WorkflowInefficient,
    Cause::Incidental,
];

/// The causes whose remedy is the execution method; they recur across requests before any profile changes.
pub const PATTERN_CAUSES: [Cause; 3] =
    [Cause::InstructionIgnored, Cause::EnvironmentGap, Cause::WorkflowInefficient];

/// How many distinct logical requests must show the same cause before a profile changes.
pub const PATTERN_MIN_REQUESTS: usize = 2;

/// The business-meaning causes: a workflow step they require may travel with the meaning change of one request.
pub const MEANING_CAUSES: [Cause; 2] = [Cause::RequirementUnclear, Cause::KnowledgeGap];

schemaset::text_enum! {
    /// What a change candidate proposes to change. The store contract has no type of its own for it: a proposal keeps
    /// it as text.
    pub enum ProposalTarget {
        Ontology = "ontology",
        Profile = "profile",
        Decision = "decision",
        Baseline = "baseline",
    }
}

/// The proposal targets the cause allows a change candidate for.
pub const fn targets(cause: Cause) -> &'static [ProposalTarget] {
    match cause {
        Cause::RequirementUnclear => &[ProposalTarget::Decision],
        Cause::KnowledgeGap => &[ProposalTarget::Ontology, ProposalTarget::Decision, ProposalTarget::Baseline],
        Cause::InstructionIgnored | Cause::EnvironmentGap | Cause::WorkflowInefficient => {
            &[ProposalTarget::Profile]
        }
        Cause::EvaluationInaccurate | Cause::Incidental => &[],
    }
}

/// Whether the cause allows a change candidate for the target.
pub fn allows(cause: Cause, target: ProposalTarget) -> bool {
    targets(cause).contains(&target)
}
