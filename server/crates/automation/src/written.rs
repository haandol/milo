//! The values tier processing writes, as JSON objects whose members stand in the order the stored records keep.
//!
//! What Milo makes itself has the order given here. What it copies from a stored record (an assessment, a review revision,
//! a rubric, a floor) is that stored value.

use cstore::{
    ApprovalCount, Evidence, PerspectiveResult, PullTierJudgment, PullTierJudgmentStatus, ReviewPerspective,
    ReviewRevision, SimilarLocation, TierBound, TierFacts, TierFactsSimilar, TierRubric, TierValidationRow,
    VerificationStrength,
};
use jsjson::{Object, Value, arr, obj};

/// The items of a JSON list; none for a value that is no list.
pub(crate) fn items(value: &Value) -> &[Value] {
    value.as_array().unwrap_or_default()
}

/// The value, or null when it is absent.
pub(crate) fn or_null(value: &Value) -> Value {
    if value.is_nullish() { Value::Null } else { value.clone() }
}

fn is_text(value: &Value, text: &str) -> bool {
    value.as_js().is_some_and(|value| *value == *text)
}

/// The stored values a judgment copies, null or absent for none.
pub(crate) struct JudgedFrom<'a> {
    pub floor: &'a Value,
    pub review: &'a Value,
    pub assessment: &'a Value,
    /// The matched extra high categories as the facts state them.
    pub extra_high: &'a Value,
    /// The positions, among the assessment's defects, of the pre-existing defects the facts confirmed: these leave
    /// `defects` for `preExistingDefects`.
    pub pre_existing: &'a [f64],
}

/// The synthesis of a tier judgment, before it is fixed to a state of the pull request (see [`fixed_judgment`]).
pub(crate) fn judged_tier(judgment: &PullTierJudgment, from: &JudgedFrom<'_>) -> Object {
    let is_stopped = judgment.status == PullTierJudgmentStatus::Stopped;
    let nothing = &Value::Undefined;
    let assessment = if is_stopped { nothing } else { from.assessment };
    let perspective = |result, name| perspective_object(result, assessment, name);
    let perspectives = &judgment.perspectives;
    let fixed = judgment.fixed.iter().map(|item| {
        obj! { "category" => item.category.as_str(), "paths" => &item.paths[..], "reasons" => &item.reasons[..] }
    });
    let extra_high = if is_stopped || from.extra_high.is_nullish() { arr![] } else { from.extra_high.clone() };
    let (defects, confirmed) = split_defects(assessment.member("defects"), from.pre_existing);
    let rubric = judgment.rubric.as_ref();
    let rubric = rubric.map(|rubric| obj! { "id" => &rubric.id, "revision" => rubric.revision });
    let mut synthesis = obj! {
        "status" => judgment.status.as_str(),
        "judged" => judgment.judged.as_str(),
        "tier" => judgment.tier.as_str(),
        "requiredApprovals" => judgment.required_approvals,
        "perspectives" => obj! {
            "business" => perspective(&perspectives.business, ReviewPerspective::Business),
            "complexity" => perspective(&perspectives.complexity, ReviewPerspective::Complexity),
            "novelty" => perspective(&perspectives.novelty, ReviewPerspective::Novelty),
            "verification" => perspective(&perspectives.verification, ReviewPerspective::Verification),
        },
        "fixed" => fixed.collect::<Value>(),
        "extraHigh" => extra_high,
        "weakening" => obj! {
            "weakens" => judgment.weakening.weakens,
            "reasons" => &judgment.weakening.reasons[..],
        },
        "defects" => defects,
        "fastLane" => Value::or_null(judgment.fast_lane.as_ref()),
        "unknownOnly" => judgment.unknown_only,
        "floor" => or_null(from.floor),
        "reasons" => &judgment.reasons[..],
        "rubric" => Value::or_null(rubric),
        "review" => or_null(from.review),
    };
    if let Some(strength) = &judgment.verification_strength {
        synthesis.set("verificationStrength", strength_object(strength));
    }
    if !confirmed.is_empty() {
        synthesis.set("preExistingDefects", confirmed);
    }
    synthesis
}

/// The assessment's own defects, and those at the positions of the pre-existing ones.
fn split_defects(stored: &Value, pre_existing: &[f64]) -> (Value, Vec<Value>) {
    if stored.is_nullish() {
        return (arr![], Vec::new());
    }
    if pre_existing.is_empty() {
        return (stored.clone(), Vec::new());
    }
    let mut own = Vec::new();
    let mut confirmed = Vec::new();
    for (place, defect) in items(stored).iter().enumerate() {
        let is_confirmed = pre_existing.iter().any(|position| position.trunc() == place as f64);
        if is_confirmed { &mut confirmed } else { &mut own }.push(defect.clone());
    }
    (own.into(), confirmed)
}

fn perspective_object(result: &PerspectiveResult, assessment: &Value, name: ReviewPerspective) -> Object {
    obj! {
        "tier" => result.tier.as_str(),
        "reasons" => &result.reasons[..],
        "conditions" => &result.conditions[..],
        "evidence" => reviewed_evidence(&result.evidence, assessment, name),
    }
}

/// The evidence a perspective's result copies from the review: that of the assessment's one judgment of the perspective.
/// Two judgments of it count as none.
fn reviewed_evidence(evidence: &[Evidence], assessment: &Value, name: ReviewPerspective) -> Value {
    if evidence.is_empty() {
        return arr![];
    }
    let mut judged = items(assessment.member("perspectives"))
        .iter()
        .filter(|item| is_text(item.member("perspective"), name.as_str()));
    match (judged.next().map(|item| item.member("evidence")), judged.next()) {
        (Some(stored), None) if !stored.is_nullish() => stored.clone(),
        _ => evidence.iter().map(evidence_object).collect(),
    }
}

fn evidence_object(item: &Evidence) -> Object {
    obj! { "path" => &item.path, "digest" => &item.digest, "quote" => &item.quote }
}

fn strength_object(strength: &VerificationStrength) -> Object {
    let mut object = obj! {
        "kinds" => strength.kinds.iter().map(|kind| kind.as_str()).collect::<Value>(),
        "missing" => strength.missing.iter().map(|gap| gap.as_str()).collect::<Value>(),
    };
    if let Some(declared) = strength.declared {
        object.set("declared", declared);
    }
    object
}

/// A judgment fixed to the state of the pull request it was made for.
pub(crate) fn fixed_judgment(synthesis: &Object, fingerprint: &str, head_sha: &str, at: i64) -> Object {
    synthesis.clone().with("fingerprint", fingerprint).with("headSha", head_sha).with("at", at)
}

/// The facts a judgment is made from. `behaviors` is the verification the caller found; the verified similar locations are
/// those of the stored `assessment`.
pub(crate) fn facts_object(facts: &TierFacts, behaviors: &Object, assessment: &Value) -> Object {
    let added = facts.added_tests.as_ref();
    let boundaries = &facts.boundaries;
    let weakening = &facts.weakening;
    let list = |list: &Option<Vec<String>>| Value::from(list.as_deref().unwrap_or_default());
    let special = facts.special.iter().map(|item| obj! { "path" => &item.path, "kind" => item.kind.as_str() });
    let fixed = facts.fixed.iter();
    let fixed = fixed.map(|item| obj! { "category" => item.category.as_str(), "paths" => &item.paths[..] });
    let extra_high = facts.extra_high.iter();
    let extra_high = extra_high.map(|item| obj! { "name" => &item.name, "paths" => &item.paths[..] });
    let mut object = obj! {
        "complete" => facts.complete,
        "lines" => facts.lines,
        "files" => facts.files,
        "paths" => &facts.paths[..],
        "addedTests" => obj! {
            "paths" => added.map_or(&[][..], |added| &added.paths[..]),
            "lines" => added.map_or(0.0, |added| added.lines),
        },
        "special" => special.collect::<Value>(),
        "fixed" => fixed.collect::<Value>(),
        "extraHigh" => extra_high.collect::<Value>(),
        "dependencies" => obj! {
            "added" => &facts.dependencies.added[..],
            "unknown" => &facts.dependencies.unknown[..],
        },
        "newPaths" => &facts.new_paths[..],
        "boundaries" => obj! {
            "contexts" => &boundaries.contexts[..],
            "rules" => &boundaries.rules[..],
            "unmapped" => &boundaries.unmapped[..],
            "importance" => boundaries.importance.as_str(),
            "unconfirmed" => boundaries.unconfirmed.unwrap_or_default(),
            "source" => Value::or_null(boundaries.source.map(|source| source.as_str())),
        },
        "similar" => similar_object(&facts.similar, assessment),
        "behaviors" => behaviors,
        "weakening" => obj! {
            "deletedTests" => &weakening.deleted_tests[..],
            "removedAssertions" => &weakening.removed_assertions[..],
            "changedAssertions" => list(&weakening.changed_assertions),
            "removedChecks" => &weakening.removed_checks[..],
            "repairedChecks" => list(&weakening.repaired_checks),
            "evidenceMatched" => weakening.evidence_matched.unwrap_or_default(),
        },
        "ontologyReady" => facts.ontology_ready,
    };
    if let Some(unread) = facts.unread.as_ref().filter(|unread| !unread.is_empty()) {
        object.set("unread", unread);
    }
    if let Some(strength) = &facts.verification_strength {
        object.set("verificationStrength", strength_object(strength));
    }
    if let Some(positions) = facts.pre_existing_defects.as_ref().filter(|positions| !positions.is_empty()) {
        object.set("preExistingDefects", &positions[..]);
    }
    object
}

fn similar_object(similar: &TierFactsSimilar, assessment: &Value) -> Object {
    let cited = items(assessment.member("similar"));
    let verified = similar.verified.iter().map(|location| cited_location(location, cited));
    let rejected = similar.rejected.iter();
    let unchecked = similar.unchecked.iter();
    let units = similar.units.iter();
    obj! {
        "verified" => verified.collect::<Value>(),
        "rejected" => rejected
            .map(|item| obj! { "path" => &item.path, "reason" => &item.reason })
            .collect::<Value>(),
        "unchecked" => unchecked
            .map(|item| obj! { "path" => &item.path, "reason" => &item.reason })
            .collect::<Value>(),
        "units" => units
            .map(|item| obj! { "unit" => &item.unit, "status" => item.status.as_str() })
            .collect::<Value>(),
    }
}

/// The similar location as the review cited it.
fn cited_location(location: &SimilarLocation, cited: &[Value]) -> Value {
    let is_cited = |item: &&Value| {
        is_text(item.member("path"), &location.path)
            && item.member("startLine").as_number() == Some(location.start_line)
            && item.member("endLine").as_number() == Some(location.end_line)
            && is_text(item.member("reason"), &location.reason)
    };
    let own = || {
        obj! {
            "path" => &location.path,
            "startLine" => location.start_line,
            "endLine" => location.end_line,
            "reason" => &location.reason,
        }
    };
    cited.iter().find(is_cited).cloned().unwrap_or_else(|| own().into())
}

/// A rubric, supplied or derived, as a policy keeps it.
pub(crate) fn rubric_object(rubric: &TierRubric) -> Object {
    let paths = &rubric.fixed_paths;
    let extra_high = rubric.extra_high.iter();
    let extra_high = extra_high.map(|item| obj! { "name" => &item.name, "paths" => &item.paths[..] });
    let lanes = rubric.fast_lanes.iter().map(|lane| {
        obj! {
            "name" => &lane.name,
            "maxLines" => lane.max_lines,
            "maxFiles" => lane.max_files,
            "allowedPaths" => &lane.allowed_paths[..],
            "excludedPaths" => &lane.excluded_paths[..],
            "purpose" => &lane.purpose,
            "maxImportance" => lane.max_importance.as_str(),
            "requiresOntology" => lane.requires_ontology,
            "changeType" => &lane.change_type,
            "allowedEffects" => lane.allowed_effects.iter().map(|effect| effect.as_str()).collect::<Value>(),
        }
    });
    obj! {
        "business" => obj! {
            "coreContexts" => &rubric.business.core_contexts[..],
            "coreRules" => &rubric.business.core_rules[..],
        },
        "complexity" => obj! {
            "low" => bound_object(&rubric.complexity.low),
            "medium" => bound_object(&rubric.complexity.medium),
        },
        "fixedPaths" => obj! {
            "permissions" => &paths.permissions[..],
            "instructions" => &paths.instructions[..],
            "ci" => &paths.ci[..],
            "policy" => &paths.policy[..],
            "contracts" => &paths.contracts[..],
            "infrastructure" => &paths.infrastructure[..],
            "storage" => &paths.storage[..],
        },
        "extraHigh" => extra_high.collect::<Value>(),
        "fastLanes" => lanes.collect::<Value>(),
    }
}

fn bound_object(bound: &TierBound) -> Object {
    obj! { "maxLines" => bound.max_lines, "maxFiles" => bound.max_files, "maxContexts" => bound.max_contexts }
}

/// An approval count. Whether the project's solo operation applies is there only while solo operation is on.
pub(crate) fn approval_object(count: &ApprovalCount) -> Object {
    let mut object = obj! {
        "headSha" => &count.head_sha,
        "required" => count.required,
        "approvers" => &count.approvers[..],
        "eligible" => &count.eligible[..],
        "unattributed" => &count.unattributed[..],
        "reasons" => &count.reasons[..],
    };
    if let Some(solo) = &count.solo_operation {
        object.set("soloOperation", obj! { "applies" => solo.applies, "reason" => &solo.reason });
    }
    object
}

/// A validation's result for one case.
pub(crate) fn row_object(row: &TierValidationRow) -> Object {
    obj! {
        "exampleId" => &row.example_id,
        "expected" => row.expected.as_str(),
        "judged" => row.judged.as_str(),
        "outcome" => row.outcome.as_str(),
        "reasons" => &row.reasons[..],
    }
}

/// The revision a review was made with.
pub(crate) fn revision_object(revision: &ReviewRevision) -> Object {
    obj! {
        "profileId" => &revision.profile_id,
        "profileRevision" => revision.profile_revision,
        "model" => &revision.model,
    }
}
