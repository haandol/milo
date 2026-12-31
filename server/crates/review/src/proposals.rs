//! Which of a review's change proposals its findings' failure causes allow.

use std::collections::HashMap;

use cstore::{Cause, ReviewKind};
use jsjson::{Object, Value};
use rules::cause::{MEANING_CAUSES, ProposalTarget, allows};

use crate::values::{is_text, items, value_key};

/// What becomes of a proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Judgement {
    Kept,
    /// Kept outside the improvement batch, for the administrator: the cause came back after guidance was added, and the
    /// proposal says why no check can catch it.
    Awaiting,
    /// Its findings' causes do not allow the change.
    Excluded,
    /// It answers an ignored instruction with neither a registered check nor a reason why there is none.
    Unchecked,
    /// As [`Judgement::Unchecked`], for a cause that came back after guidance was added.
    UncheckedRequired,
}

impl Judgement {
    pub(crate) fn is_kept(self) -> bool {
        matches!(self, Judgement::Kept | Judgement::Awaiting)
    }
}

/// The causes of the findings, by the [`value_key`] of each finding's id; None for a cause the rules do not know, which
/// allows nothing.
pub(crate) type Causes = HashMap<String, Option<Cause>>;

/// Judges the proposals of one review.
pub(crate) struct Judge<'a> {
    causes: &'a Causes,
    proposals: &'a [Value],
    pattern: Option<Pattern>,
}

/// What a pattern review groups.
struct Pattern {
    causes: Vec<Cause>,
    /// The causes guidance alone no longer answers.
    check_required: Vec<Cause>,
}

impl<'a> Judge<'a> {
    pub(crate) fn new(evidence: &Object, causes: &'a Causes, proposals: &'a [Value]) -> Judge<'a> {
        let listed = |list: &str| {
            let causes = items(evidence.member("pattern").member(list)).iter();
            causes.filter_map(cause).collect()
        };
        let is_pattern = is_text(evidence.member("kind"), ReviewKind::Pattern.as_str());
        let pattern =
            is_pattern.then(|| Pattern { causes: listed("causes"), check_required: listed("checkRequiredCauses") });
        Judge { causes, proposals, pattern }
    }

    pub(crate) fn is_of_pattern(&self) -> bool {
        self.pattern.is_some()
    }

    pub(crate) fn judge(&self, proposal: &Value) -> Judgement {
        let causes = self.causes_of(proposal);
        let is_profile = is_text(proposal.member("target"), ProposalTarget::Profile.as_str());
        let is_allowed = match &self.pattern {
            Some(pattern) => is_profile && pattern.groups(&causes),
            None if is_profile => self.is_required_step(proposal, &causes),
            None => self.changes_meaning(proposal),
        };
        if !is_allowed {
            return Judgement::Excluded;
        }
        if !is_profile || has_text(proposal.member("registeredCheck")) {
            return Judgement::Kept;
        }
        let has_reason = has_text(proposal.member("noCheckReason"));
        if self.pattern.as_ref().is_some_and(|pattern| pattern.requires_check(&causes)) {
            if has_reason { Judgement::Awaiting } else { Judgement::UncheckedRequired }
        } else if causes.contains(&Some(Cause::InstructionIgnored)) && !has_reason {
            Judgement::Unchecked
        } else {
            Judgement::Kept
        }
    }

    fn causes_of(&self, proposal: &Value) -> Vec<Option<Cause>> {
        let cause_of = |id: &Value| self.causes.get(&value_key(id)).copied().flatten();
        items(proposal.member("findingIds")).iter().map(cause_of).collect()
    }

    /// Whether the proposal changes business meaning, that is anything but the profile, and all its causes allow it.
    fn changes_meaning(&self, proposal: &Value) -> bool {
        let target = proposal.member("target").as_js().and_then(|target| ProposalTarget::parse(&target.lossy()));
        let allows_target =
            |cause: &Option<Cause>| cause.zip(target).is_some_and(|(cause, target)| allows(cause, target));
        target != Some(ProposalTarget::Profile) && self.causes_of(proposal).iter().all(allows_target)
    }

    /// Whether a profile proposal of one request's review adds a workflow step that the review's own meaning change of the
    /// same findings requires: the step names at least one of the boundaries, rules, decisions or scenarios that change
    /// alters.
    fn is_required_step(&self, proposal: &Value, causes: &[Option<Cause>]) -> bool {
        let is_meaning = |cause: &Option<Cause>| cause.is_some_and(|cause| MEANING_CAUSES.contains(&cause));
        let named = references(proposal);
        let requires_step = |other: &Value| {
            self.changes_meaning(other)
                && shares_finding(proposal, other)
                && references(other).iter().any(|reference| named.contains(reference))
        };
        !proposal.member("workflowJson").is_null()
            && causes.iter().all(is_meaning)
            && self.proposals.iter().any(requires_step)
    }
}

impl Pattern {
    /// Whether the causes are exactly one of those the review groups.
    fn groups(&self, causes: &[Option<Cause>]) -> bool {
        let Some(Some(cause)) = causes.first() else { return false };
        causes.iter().all(|other| *other == Some(*cause)) && self.causes.contains(cause)
    }

    fn requires_check(&self, causes: &[Option<Cause>]) -> bool {
        causes.iter().flatten().any(|cause| self.check_required.contains(cause))
    }
}

pub(crate) fn cause(value: &Value) -> Option<Cause> {
    value.as_js().and_then(|text| Cause::parse(&text.lossy()))
}

fn shares_finding(a: &Value, b: &Value) -> bool {
    let of_a = items(a.member("findingIds"));
    items(b.member("findingIds")).iter().any(|id| of_a.iter().any(|own| js::strict_equal(own, id)))
}

/// The business elements a proposal names, each kind kept apart.
fn references(proposal: &Value) -> Vec<(&'static str, &Value)> {
    let lists = ["contextIds", "ruleIds", "adrPaths", "scenarioIds"];
    lists.iter().flat_map(|list| items(proposal.member(list)).iter().map(|id| (*list, id))).collect()
}

/// Whether the value is a text with something besides white space.
fn has_text(value: &Value) -> bool {
    value.as_js().is_some_and(|text| !text.trim().is_empty())
}
