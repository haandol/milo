//! The recorded requests of every route, sent again.

use apptest::{Case, RECORDING, replay};
use store::Kind;

/// Why a recorded request cannot be sent again; None when it can.
fn left_out(case: &Case) -> Option<&'static str> {
    let is_keyed = case.request.headers.contains_key("idempotency-key");
    if case.route == "POST /api/projects/:projectId/requests" && case.response.status < 300 && !is_keyed {
        return Some("the request's logical key hashes an idempotency key that is drawn at random");
    }
    if case.response.status == 500 && case.response.body.contains("internal_error") {
        return Some("its test made a write of the store fail");
    }
    if case.route == "PUT /api/projects/:projectId/members/:id" && case.test.contains("re-adds a removed member") {
        return Some("the revisions of a removed membership were not recorded");
    }
    if reads_what_no_store_holds(case) {
        return Some("its test stored a record that the contract refuses");
    }
    None
}

/// Whether the request started from a record that the contract refuses and that its route reads.
fn reads_what_no_store_holds(case: &Case) -> bool {
    let documents = RECORDING.documents(case);
    let mut refused =
        documents.iter().filter(|document| cstore::validate(&document.kind, document.body.as_bytes()).is_err());
    if case.route == "POST /api/projects/:projectId/runs/:id/publish" {
        let records = RECORDING.records(case.before);
        return refused.any(|pull| {
            pull.kind == Kind::Pulls.as_str()
                && records.object(Kind::Pulls, &pull.id).text("runId") == case.segment(3)
        });
    }
    is_of_review(&case.route) && refused.next().is_some()
}

/// Whether the route is one of the review automation's or of the trackers' connections.
fn is_of_review(route: &str) -> bool {
    let of_review = [
        "/refresh",
        "/classify",
        "/merge",
        "/counterexamples",
        "/tier-floor",
        "/validate",
        "/review-mode",
        "/examples",
        "/policies",
        "/evaluation-cases/:id/archive",
    ];
    let is_view = route.contains("/collections/") || route.contains("/revisions/");
    let is_of_review = of_review.iter().any(|end| route.ends_with(end)) || route.contains("/policies/:id/");
    route.contains("/event-connections") || is_of_review && !is_view
}

#[tokio::test(flavor = "multi_thread")]
async fn every_request_is_answered_and_writes_as_recorded() {
    // A recorded request that stops being sent again would go unnoticed otherwise.
    assert_eq!((RECORDING.cases.len(), RECORDING.cases.iter().filter_map(left_out).count()), (1841, 129));
    let differences = replay(|case| left_out(case).is_none()).await;
    assert!(differences.is_empty(), "{} differences\n{}", differences.len(), differences.join("\n"));
}
