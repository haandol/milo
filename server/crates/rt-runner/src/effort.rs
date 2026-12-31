//! How much a model process reasons, which only its stage decides. High: the answer steers or gates later work directly.
//! Medium: the runner or a person checks it before it takes effect.

use domain::Stage;
use rt_sandbox::sandbox::Effort;

pub(crate) const PLAN: Effort = Effort::High;
pub(crate) const PROBE_WRITER: Effort = Effort::Medium;
pub(crate) const JUDGE: Effort = Effort::High;

/// A pull request review's, and that of a verification of tier criteria.
pub(crate) const ASSESS: Effort = Effort::High;

/// The effort of a run's own stage, with every step of its workflow.
pub(crate) fn of_stage(stage: Stage) -> Effort {
    match stage {
        Stage::Decision | Stage::Baseline | Stage::Ontology | Stage::Review => Effort::Medium,
        Stage::Analysis | Stage::Change => Effort::High,
    }
}
