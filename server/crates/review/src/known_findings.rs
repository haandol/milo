//! What the evidence itself shows, whatever the review says of it.

use cstore::{BenchmarkArmResultStatus, BusinessVerificationVerdict};
use jsjson::{Object, Value, obj};
use platform::hash;

use crate::values::{ValueSet, ids, is_text, items};

/// The findings a review may not overwrite: each violated business verification of a session's round, and each required
/// scenario of it whose check did not pass.
pub(crate) fn known_findings(evidence: &Object) -> Vec<Value> {
    let observations = items(evidence.member("observations"));
    let mut known = Vec::new();
    for session in items(evidence.member("sessions")) {
        let run_id = session.member("runId");
        let seen = Seen { run_id, observations };
        let attempts = items(session.member("attempts"));
        if attempts.is_empty() {
            seen.add_known(session.member("rounds"), session.member("businessVerification"), &mut known);
        }
        for attempt in attempts {
            seen.add_known(attempt.member("round"), attempt.member("businessVerification"), &mut known);
        }
    }
    known
}

/// What was observed of one run.
struct Seen<'a> {
    run_id: &'a Value,
    observations: &'a [Value],
}

impl Seen<'_> {
    /// The ids of the run's observations of the kinds, or of all its observations when none is named.
    fn evidence_ids(&self, kinds: &[&str]) -> Value {
        let is_cited = |item: &&Value| {
            let is_of_kind = kinds.is_empty() || kinds.iter().any(|kind| is_text(item.member("kind"), kind));
            js::strict_equal(item.member("runId"), self.run_id) && is_of_kind
        };
        self.observations.iter().filter(is_cited).map(|item| item.member("id")).collect()
    }

    fn add_known(&self, round: &Value, proof: &Value, known: &mut Vec<Value>) {
        if is_text(proof.member("verdict"), BusinessVerificationVerdict::Violated.as_str()) {
            known.push(self.violation(round, proof).into());
        }
        for scenario in items(proof.member("scenarios")) {
            if !is_text(scenario.member("status"), BenchmarkArmResultStatus::Passed.as_str()) {
                known.push(self.unpassed_scenario(round, scenario).into());
            }
        }
    }

    fn violation(&self, round: &Value, proof: &Value) -> Object {
        let reasons: Vec<String> =
            items(proof.member("reasons")).iter().map(|reason| js::string(reason).into_lossy()).collect();
        let units = items(proof.member("workUnits"));
        let ids_of = |list: &str| {
            let of_units: ValueSet = units.iter().flat_map(|unit| items(unit.member(list))).collect();
            of_units.into_list()
        };
        obj! {
            "id" => hash([&"observed".into(), self.run_id, round]),
            "verdict" => "violated",
            "summary" => format!("{}회차: {}", js::string(round), reasons.join(" ")),
            "contextIds" => units.iter().map(|unit| unit.member("contextId")).collect::<Value>(),
            "ruleIds" => ids_of("ruleIds"),
            "handoffIds" => ids_of("handoffIds"),
            "scenarioIds" => ids(items(proof.member("scenarios"))).collect::<Value>(),
            "evidenceIds" => self.evidence_ids(&[]),
        }
    }

    fn unpassed_scenario(&self, round: &Value, scenario: &Value) -> Object {
        let id = scenario.member("id");
        let summary = format!(
            "{}회차 필수 업무 시나리오의 실제 검사가 {}입니다: {}",
            js::string(round),
            js::string(scenario.member("status")),
            js::string(id),
        );
        obj! {
            "id" => hash([&"scenario".into(), self.run_id, round, id]),
            "verdict" => "unknown",
            "summary" => summary,
            "contextIds" => Value::Array(Vec::new()),
            "ruleIds" => scenario.member("ruleIds"),
            "handoffIds" => scenario.member("handoffIds"),
            "scenarioIds" => [id],
            "evidenceIds" => self.evidence_ids(&["check", "outcome"]),
        }
    }
}
