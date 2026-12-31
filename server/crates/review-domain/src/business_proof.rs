//! What a business verification is bound to, and whether a run's stored one still proves the run's change.

use cruntime::Limits;
use cstore::{BusinessAssessment, BusinessVerification, BusinessVerificationVerdict, Run};
use domain::{Stage, WorkflowProfile, recorded_checks_passed, registered_check, validate_workflow_execution};
use jsjson::{Object, Value};
use rules::improvement::scenarios_preserved;
use serde::de::DeserializeOwned;

use crate::digest::{digest, digest_text, evidence_payload, or_null};

/// The JSON a verification is digested over: the base commit, the business scope, the change and the results of its
/// checks.
pub(crate) struct Verified<'a> {
    pub source_sha: &'a str,
    pub scope: &'a Value,
    pub changes: &'a Value,
    pub checks: &'a Value,
}

impl Verified<'_> {
    /// Whether the evaluation assessed exactly this.
    pub fn is_assessed_by(&self, assessment: &BusinessAssessment) -> bool {
        let evidence = |value: &Value| digest_text(evidence_payload(value));
        assessment.source_sha == self.source_sha
            && assessment.scope_digest == evidence(self.scope)
            && assessment.change_digest == evidence(self.changes)
            && assessment.check_digest == evidence(self.checks)
    }

    /// Whether the verification judged exactly this under the profile.
    fn is_judged_by(&self, proof: &BusinessVerification, profile: &Value) -> bool {
        proof.source_sha == self.source_sha
            && proof.scope_digest == digest(self.scope)
            && proof.change_digest == digest(self.changes)
            && proof.check_digest == digest(self.checks)
            && proof.profile_digest == profile_digest(profile)
    }
}

/// The digest of a profile's checks and workflow.
pub(crate) fn profile_digest(profile: &Value) -> String {
    let judged = ["checks", "workflow"].map(|key| (key, profile.member(key)));
    digest(&judged.into_iter().collect::<Object>().into())
}

/// The value as a contract type; None when it does not fit.
pub(crate) fn read<T: DeserializeOwned>(value: &Value) -> Option<T> {
    jsjson::from_value(value.clone()).ok()
}

/// Whether a run, as it is stored, may be published and automated: both require the same source, scope, workflow and
/// actual results that were checked. A run without this evidence remains readable but cannot authorize fresh ordinary
/// delivery.
pub fn business_verification_passed(run: &Object) -> bool {
    let (changes, checks, profile) = (run.member("changes"), run.member("checks"), run.member("profile"));
    if changes.is_undefined() || checks.is_undefined() {
        return false;
    }
    let Some(stored) = read::<Run>(&run.into()) else { return false };
    let Some(proof) = &stored.business_verification else { return false };
    let verified = Verified {
        source_sha: &stored.source_sha,
        scope: or_null(run.member("analysisSnapshot").member("workScope")),
        changes,
        checks,
    };
    let scope = stored.analysis_snapshot.get().and_then(|analysis| analysis.work_scope.as_ref());
    let required = stored.required_scenarios.as_deref().unwrap_or_default();
    proof.verdict == BusinessVerificationVerdict::Passed
        && proof.assessment.as_ref().is_some_and(|assessment| verified.is_assessed_by(assessment))
        && verified.is_judged_by(proof, profile)
        && recorded_checks_passed(&stored.profile.checks, &stored.checks)
        && scenarios_preserved(required, scope.map_or(&[], |scope| &scope.scenarios))
        && (!profile.member("workflow").truthy() || workflow_completed(&stored, run))
}

/// Whether the run is workflow work and what it observed is a whole path through its profile's workflow.
fn workflow_completed(stored: &Run, run: &Object) -> bool {
    let profile = run.member("profile");
    let parts = read::<Vec<Stage>>(profile.member("stages")).zip(read::<Limits>(profile.member("limits")));
    let (Some((stages, limits)), Some(observations)) = (parts, read::<Vec<_>>(run.member("workflowObservations")))
    else {
        return false;
    };
    let workflow = WorkflowProfile {
        stages,
        checks: stored.profile.checks.iter().map(registered_check).collect(),
        limits,
        workflow: Some(profile.member("workflow").clone()),
    };
    reviewtier::is_workflow_run(stored.kind)
        && Stage::parse(stored.kind.as_str())
            .is_some_and(|stage| validate_workflow_execution(&workflow, stage, &observations).is_ok())
}
