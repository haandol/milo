//! What tells a processing iteration and a review's evidence apart, and which runs are reviewed.

use jsjson::Value;
use review::{is_reviewable, iteration_id, review_evidence_digest};

use crate::recording::RECORDING;

#[test]
fn an_iteration_is_known_by_its_request_revision_and_combination() {
    for iteration in RECORDING.iterations.iter().chain(&RECORDING.variants) {
        let found = iteration_id(&iteration.run);
        assert_eq!(found, iteration.iteration_id, "{}", iteration.run.text("id"));
        if let Some(recorded) = &iteration.recorded {
            assert_eq!(found, *recorded, "{}", iteration.run.text("id"));
        }
    }
}

#[test]
fn a_run_is_reviewed_once_it_ended_or_waits_for_someone() {
    for run in &RECORDING.terminal {
        assert_eq!(is_reviewable(run.status), run.terminal, "{}", run.status);
    }
}

/// A repeated receipt may advance what storage says of a run without making new evidence.
#[test]
fn a_session_revision_does_not_change_the_evidence_digest() {
    for case in &RECORDING.digests {
        let digest = review_evidence_digest(&case.evidence);
        assert_eq!((&digest, &digest), (&case.digest, &case.recorded));

        let mut moved = case.evidence.clone();
        let sessions = moved.get_mut("sessions").and_then(Value::as_array_mut).expect("sessions");
        for session in sessions.iter_mut().filter_map(Value::as_object_mut) {
            session.set("revision", 999);
        }
        assert_eq!(review_evidence_digest(&moved), digest);
    }
}
