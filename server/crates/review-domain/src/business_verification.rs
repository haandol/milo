//! Whether a change does what the business scope its request fixed says, judged from what actually ran.

use std::sync::LazyLock;

use cruntime::{
    ProbeReceipt as RuntimeReceipt, RuntimeSnapshot, RuntimeSnapshotFileMode, TicketReviewScenarioBehavior,
};
use cstore::{
    BenchmarkArmResultStatus, BusinessAssessment, BusinessScenario, BusinessVerification,
    BusinessVerificationScenario, BusinessVerificationScenarioEvidence, BusinessVerificationSharedScope,
    BusinessVerificationVerdict, BusinessVerificationWorkUnit, CheckResult, DevelopmentCheck, FileChange,
    ProbeReceipt,
};
use domain::{ProbeProof, added_test_paths, is_check_configuration_path, probe_evidence, recorded_checks_passed};
use indexmap::IndexSet;
use js::Regexp;
use jsjson::Value;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::boundaries::matches_any;
use crate::business_proof::{Verified, profile_digest, read};
use crate::digest::{digest, digest_text, evidence_payload, or_null};
use crate::source::Source;

/// What [`verify_business_change`] judges. The JSON values are as the caller holds them, since their digests are digests
/// of exactly that JSON; a null or undefined one is absent.
#[derive(Clone, Copy)]
pub struct BusinessChange<'a> {
    /// The analysis the run fixed: its business scope and scenarios.
    pub analysis: &'a Value,
    pub profile: &'a Value,
    /// The fixed base commit.
    pub snapshot: &'a RuntimeSnapshot,
    /// The change's files.
    pub changes: &'a Value,
    /// The results of the registered checks on the change.
    pub checks: &'a Value,
    /// Whether the required execution evidence of actual inputs, outputs and handoffs is complete.
    pub workflow_complete: bool,
    /// The independent evaluation's assessment, when it returned one.
    pub assessment: &'a Value,
    /// The probes fixed for the plan revision; absent on its first evaluation, which fixes the assessment's own.
    pub probes: &'a Value,
    /// The plan revision the change is evaluated against; an assessment of another revision proves nothing.
    pub plan_revision: Option<f64>,
    /// The evaluation accepted the scenarios no plan could execute as unexecuted.
    pub accepted: bool,
}

/// Verifies scope membership and every frozen scenario's registered checks on the actual returned change, and each
/// scenario's execution evidence from the evaluation's receipts.
///
/// The evaluation never saw the code, so a scenario is met only by a receipt of its fixed probe; one the evaluation
/// accepted without any (`accepted`, no plan could execute it) is left unconfirmed as unexecuted and does not keep the
/// change from passing.
///
/// The checks that earn ordinary delivery cannot be weakened by the same change: changing or deleting an existing test,
/// test data or snapshot, and changing, deleting or adding CI, build or test-runner configuration (see
/// [`is_check_configuration_path`]) or the program a registered check runs, keeps the result unknown for separate review.
/// Adding a new test case stays allowed. An empty or unsupported case stays unknown.
///
/// A bootstrap change (no registered check) has no check to earn or weaken: a scenario is met by its execution evidence
/// alone and the checks, CI and test configuration it brings in are left to the people who review its draft, so its
/// passing verdict never makes it ordinary (see [`business_verification_passed`](crate::business_verification_passed)).
pub fn verify_business_change(input: &BusinessChange<'_>) -> BusinessVerification {
    let verified = Verified {
        source_sha: &input.snapshot.sha,
        scope: or_null(input.analysis.member("workScope")),
        changes: or_null(input.changes),
        checks: or_null(input.checks),
    };
    let assessment = read::<BusinessAssessment>(input.assessment);
    let mut result = BusinessVerification {
        source_sha: input.snapshot.sha.clone(),
        scope_digest: digest(verified.scope),
        change_digest: digest(verified.changes),
        check_digest: digest(verified.checks),
        profile_digest: profile_digest(input.profile),
        assessment: assessment.clone(),
        ..BusinessVerification::new(BusinessVerificationVerdict::Unknown)
    };
    let Some(delivered) = Delivered::read(input) else {
        result.reasons.push("현재 변경에 고정한 업무 범위·시나리오가 없습니다.".to_owned());
        return result;
    };
    let Delivered { scope, registered, changes, checks } = &delivered;

    if changes.is_empty() {
        result.reasons.push("업무 동작에 반영할 실제 변경이 없습니다.".to_owned());
    }
    let violations = delivered.violations(input.snapshot);
    if !violations.is_empty() {
        result.verdict = BusinessVerificationVerdict::Violated;
        result.reasons.extend(violations);
    }
    if !registered.is_empty() {
        result.reasons.extend(delivered.changed_verification(input.snapshot));
    }
    result.work_units = delivered.work_units();
    result.shared_scope = delivered.shared_scope();

    let assessment = assessment.as_ref().filter(|assessment| {
        verified.is_assessed_by(assessment)
            && input.plan_revision.is_none_or(|revision| assessment.plan_revision == revision)
    });
    if assessment.is_none() {
        result.reasons.push("같은 변경과 계획으로 실행한 평가 근거가 없습니다.".to_owned());
    }
    let fixed = input.probes.as_array().filter(|probes| !probes.is_empty());
    let evaluation = Evaluation {
        registered,
        checks,
        assessment,
        probes: fixed.or(input.assessment.member("probes").as_array()).unwrap_or_default(),
        accepted: input.accepted,
    };
    for scenario in &scope.scenarios {
        let proof = evaluation.proof(scenario);
        result.reasons.extend(proof.failure(scenario));
        result.scenarios.push(evaluation.judge(scenario, proof));
    }
    if !input.workflow_complete {
        result.reasons.push("실제 입력·결과·인계의 필수 실행 근거가 미완료입니다.".to_owned());
    }
    if !checks_held(registered, checks) {
        result.reasons.push("같은 변경의 모든 필수 등록 검사가 확인되지 않았습니다.".to_owned());
    }
    if result.scenarios.is_empty() || !result.scenarios.iter().all(is_settled) {
        result.reasons.push("필수 업무 시나리오의 검사 결과가 미확인 또는 실패입니다.".to_owned());
    }
    if result.reasons.is_empty() {
        result.verdict = BusinessVerificationVerdict::Passed;
    }
    result
}

/// Whether nothing is left to confirm about the scenario: it is met, or was accepted as unexecuted.
fn is_settled(scenario: &BusinessVerificationScenario) -> bool {
    match scenario.status {
        BenchmarkArmResultStatus::Passed => true,
        BenchmarkArmResultStatus::Unknown => {
            scenario.evidence == Some(BusinessVerificationScenarioEvidence::Unexecuted)
        }
        BenchmarkArmResultStatus::Failed => false,
    }
}

/// Whether the results hold every registered check passing or, without a registered check, there is none.
fn checks_held(registered: &[DevelopmentCheck], results: &[CheckResult]) -> bool {
    if registered.is_empty() { results.is_empty() } else { recorded_checks_passed(registered, results) }
}

/// An analysis with the members of its business scope a change is judged against. Nothing else is read, so a scope that
/// lacks what the contract added later is judged as before.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FixedAnalysis {
    source_sha: String,
    work_scope: Option<FixedScope>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct FixedScope {
    work_units: Vec<FixedUnit>,
    shared_scope: Vec<FixedShared>,
    scenarios: Vec<BusinessScenario>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct FixedUnit {
    id: String,
    context_id: String,
    allowed_paths: Vec<String>,
    rule_ids: Vec<String>,
    handoff_ids: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct FixedShared {
    id: String,
    context_ids: Vec<String>,
    responsibility: String,
    allowed_paths: Vec<String>,
    rule_ids: Vec<String>,
}

/// A change, the results of its checks and the scope it was to stay in.
struct Delivered {
    scope: FixedScope,
    registered: Vec<DevelopmentCheck>,
    changes: Vec<FileChange>,
    checks: Vec<CheckResult>,
}

impl Delivered {
    /// None without a scope fixed for the base commit, or when a part cannot be read: nothing is judged from a part.
    fn read(input: &BusinessChange<'_>) -> Option<Delivered> {
        let analysis = read::<FixedAnalysis>(input.analysis)?;
        if analysis.source_sha != input.snapshot.sha {
            return None;
        }
        Some(Delivered {
            scope: analysis.work_scope?,
            registered: list(input.profile.member("checks"))?,
            changes: list(input.changes)?,
            checks: list(input.checks)?,
        })
    }

    /// Why the change is outside its scope: files no work unit or shared scope allows, and files several business
    /// boundaries own without a shared scope that covers those boundaries.
    fn violations(&self, snapshot: &RuntimeSnapshot) -> Vec<String> {
        // A new test file the base lacked changes no behavior, and a build that changes code must add one, so it is in
        // scope wherever the repository keeps its tests; check configuration is not.
        let added_tests = added_test_paths(snapshot, &self.changes);
        let is_added_test = |path: &str| added_tests.contains(path) && !is_check_configuration_path(path);
        let paths = self.changes.iter().map(|change| change.path.as_str());
        let outside = paths.clone().filter(|path| !is_added_test(path) && !self.is_in_scope(path));
        let outside = outside.map(|path| format!("검토한 업무 범위 밖의 변경입니다: {path}"));
        let unshared = paths.filter(|path| self.lacks_shared_responsibility(path));
        outside
            .chain(unshared.map(|path| format!("여러 업무 경계의 공통 책임을 검토해야 합니다: {path}")))
            .collect()
    }

    fn is_in_scope(&self, path: &str) -> bool {
        self.scope.work_units.iter().any(|unit| matches_any(path, &unit.allowed_paths))
            || self.scope.shared_scope.iter().any(|shared| matches_any(path, &shared.allowed_paths))
    }

    fn lacks_shared_responsibility(&self, path: &str) -> bool {
        let units = self.scope.work_units.iter().filter(|unit| matches_any(path, &unit.allowed_paths));
        let owners: IndexSet<&String> = units.map(|unit| &unit.context_id).collect();
        owners.len() > 1
            && !self.scope.shared_scope.iter().any(|shared| {
                matches_any(path, &shared.allowed_paths) && owners.iter().all(|id| shared.context_ids.contains(id))
            })
    }

    /// Why the change's own checks prove less: it changes an existing test, or changes or adds what decides what the
    /// checks do.
    fn changed_verification(&self, snapshot: &RuntimeSnapshot) -> Vec<String> {
        let base = Source::new(snapshot);
        let mut reasons = Vec::new();
        for change in &self.changes {
            let configuration = self.is_check_program(&change.path) || is_check_configuration_path(&change.path);
            let Some(original) = base.file(&change.path) else {
                if configuration {
                    reasons.push(format!("새 검사·CI 설정을 별도로 확인해야 합니다: {}", change.path));
                }
                continue;
            };
            let executable = original.mode == Some(RuntimeSnapshotFileMode::The100755);
            let same = original.content == change.content
                && original.encoding.as_str() == change.encoding.as_str()
                && change.executable.is_none_or(|changed| changed == executable);
            if (configuration || is_test_or_its_data(&change.path)) && !same {
                reasons.push(format!("기존 검사·CI 근거의 변경을 별도로 확인해야 합니다: {}", change.path));
            }
        }
        reasons
    }

    /// Whether a registered check runs the file as its program. An operand of a syntax check or inline code is the
    /// implementation under test, not the verifier's program.
    fn is_check_program(&self, path: &str) -> bool {
        self.registered.iter().any(|check| {
            check.command.iter().take(2).any(|word| word == path || word.strip_prefix("./") == Some(path))
                && !check.command.iter().any(|word| matches!(word.as_str(), "--check" | "-c" | "-e" | "--eval"))
        })
    }

    fn changed_within(&self, patterns: &[String]) -> Vec<String> {
        let paths = self.changes.iter().map(|change| &change.path);
        paths.filter(|path| matches_any(path, patterns)).cloned().collect()
    }

    fn work_units(&self) -> Vec<BusinessVerificationWorkUnit> {
        let judged = |unit: &FixedUnit| BusinessVerificationWorkUnit {
            id: unit.id.clone(),
            context_id: unit.context_id.clone(),
            paths: self.changed_within(&unit.allowed_paths),
            rule_ids: unit.rule_ids.clone(),
            handoff_ids: unit.handoff_ids.clone(),
        };
        self.scope.work_units.iter().map(judged).collect()
    }

    fn shared_scope(&self) -> Vec<BusinessVerificationSharedScope> {
        let judged = |shared: &FixedShared| BusinessVerificationSharedScope {
            id: shared.id.clone(),
            context_ids: shared.context_ids.clone(),
            responsibility: shared.responsibility.clone(),
            paths: self.changed_within(&shared.allowed_paths),
            rule_ids: shared.rule_ids.clone(),
        };
        self.scope.shared_scope.iter().map(judged).collect()
    }
}

/// A list of contract values, empty when it is absent; None when it cannot be read.
fn list<T: DeserializeOwned>(value: &Value) -> Option<Vec<T>> {
    if value.is_nullish() { Some(Vec::new()) } else { read(value) }
}

/// Whether a path names a test or what it expects: test directories, test data, snapshots and end-to-end suites across the
/// supported toolchains, `*.test.*`, `*.spec.*`, Go `*_test.go`, Ruby `*_spec.rb`, Python `test_*` and `*_test.py`,
/// Cypress `*.cy.*`, golden files, and other files named after a test runner.
fn is_test_or_its_data(path: &str) -> bool {
    static DIRECTORY: LazyLock<Regexp> = LazyLock::new(|| {
        Regexp::new(r"(^|\/)(tests?|__tests__|spec|testdata|__snapshots__|__fixtures__|cypress|e2e)(\/|$)", "")
    });
    static FILE: LazyLock<Regexp> = LazyLock::new(|| {
        Regexp::new(
            r"(?:^|\/)(?:test_[^/]+|[^/]+[._](?:test|spec)\.[^/]+|[^/]+\.cy\.[^/]+|[^/]+\.(?:snap|golden)|[^/]*(?:jest|vitest|pytest|playwright|cypress|mocha|karma)[^/]*)$",
            "",
        )
    });
    DIRECTORY.test(path) || FILE.test(path)
}

/// What the registered checks and the independent evaluation returned for the change.
struct Evaluation<'a> {
    registered: &'a [DevelopmentCheck],
    checks: &'a [CheckResult],
    /// The assessment of exactly this change and plan.
    assessment: Option<&'a BusinessAssessment>,
    /// The fixed probes, as JSON: a receipt names the digest of one.
    probes: &'a [Value],
    accepted: bool,
}

/// What a scenario's fixed probe proves, with its receipt.
struct Proof<'a> {
    receipt: Option<&'a ProbeReceipt>,
    proves: ProbeProof,
}

impl Proof<'_> {
    /// How the probe failed the scenario, when it did.
    fn failure(&self, scenario: &BusinessScenario) -> Option<String> {
        let changed = scenario.behavior == Some(cstore::TicketReviewScenarioBehavior::Changed);
        let outcome =
            if changed { "변경 전과 변경 후 모두 실패" } else { "변경 전 통과, 변경 후 실패" };
        let id = &scenario.id;
        (self.proves == ProbeProof::Failed)
            .then(|| format!("업무 시나리오 {id}의 평가 프로브가 기대 결과를 확인하지 못했습니다: {outcome}"))
    }
}

impl<'a> Evaluation<'a> {
    fn proof(&self, scenario: &BusinessScenario) -> Proof<'a> {
        let receipt = self.receipt(&scenario.id);
        let behavior =
            scenario.behavior.and_then(|behavior| TicketReviewScenarioBehavior::parse(behavior.as_str()));
        let observed = receipt.and_then(|receipt| read::<RuntimeReceipt>(&jsjson::to_value(receipt).ok()?));
        Proof { receipt, proves: probe_evidence(behavior, observed.as_ref()) }
    }

    /// The receipt of exactly the scenario's fixed probe; a probe the run did not fix proves nothing.
    fn receipt(&self, scenario_id: &str) -> Option<&'a ProbeReceipt> {
        let assessment = self.assessment?;
        let probe = self
            .probes
            .iter()
            .find(|probe| probe.member("scenarioId").as_js().is_some_and(|id| id == scenario_id))?;
        let digest = digest_text(evidence_payload(probe));
        assessment.receipts.iter().find(|receipt| receipt.scenario_id == scenario_id && receipt.digest == digest)
    }

    fn judge(&self, scenario: &BusinessScenario, proof: Proof<'_>) -> BusinessVerificationScenario {
        let named = |name: &String| scenario.check_refs.contains(name);
        let registered: Vec<DevelopmentCheck> =
            self.registered.iter().filter(|check| named(&check.name)).cloned().collect();
        let checks: Vec<CheckResult> = self.checks.iter().filter(|check| named(&check.name)).cloned().collect();
        let checked = self.names_known_checks(scenario) && checks_held(&registered, &checks);
        let met = checked && proof.proves == ProbeProof::Executed;
        // Accepted without execution evidence: its checks passed, nothing failed, and no plan could execute it.
        let unexecuted = self.assessment.is_some() && self.accepted && checked && proof.proves == ProbeProof::None;
        let failed = proof.proves == ProbeProof::Failed
            || checks.iter().any(|check| check.status == BenchmarkArmResultStatus::Failed);
        BusinessVerificationScenario {
            id: scenario.id.clone(),
            criterion: scenario.criterion.clone(),
            input: scenario.input.clone(),
            expected_outcome: scenario.expected_outcome.clone(),
            behavior: scenario.behavior,
            rule_ids: scenario.rule_ids.clone(),
            handoff_ids: scenario.handoff_ids.clone(),
            check_refs: scenario.check_refs.clone(),
            status: if met {
                BenchmarkArmResultStatus::Passed
            } else if failed {
                BenchmarkArmResultStatus::Failed
            } else {
                BenchmarkArmResultStatus::Unknown
            },
            checks,
            evidence: Some(if met {
                BusinessVerificationScenarioEvidence::Executed
            } else if unexecuted {
                BusinessVerificationScenarioEvidence::Unexecuted
            } else {
                BusinessVerificationScenarioEvidence::BusinessVerificationScenarioEvidenceNone
            }),
            probe: proof.receipt.cloned(),
        }
    }

    /// Whether the scenario names registered checks only and at least one, or none when no check is registered.
    fn names_known_checks(&self, scenario: &BusinessScenario) -> bool {
        let registered = |name: &String| self.registered.iter().any(|check| check.name == *name);
        scenario.check_refs.is_empty() == self.registered.is_empty() && scenario.check_refs.iter().all(registered)
    }
}
