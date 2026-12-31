use std::collections::HashSet;

use super::RECORDING;

fn accepted(name: &str) -> HashSet<String> {
    RECORDING.answer("acceptedDecisionPaths", name)
}

#[test]
fn an_accepted_decision_needs_its_own_decision_and_a_proposed_one_does_not() {
    assert!(accepted("decisions/fixture").contains("docs/adr/orders/0001-order.md"));
    let proposed = accepted("decisions/proposed");
    assert!(!proposed.contains("docs/adr/orders/0002-refund.md"));
    assert!(!proposed.contains("docs/adr/orders/0003-export.md"));
}

#[test]
fn a_documents_first_status_section_decides() {
    let accepted = accepted("decisions/documents");
    for (path, is_accepted) in [
        // CRLF line endings, and a lone carriage return that ends a line.
        ("docs/adr/a/crlf.md", true),
        ("docs/adr/a/carriage.md", true),
        // Emphasis marks before the status.
        ("docs/adr/a/bold.md", true),
        ("docs/adr/a/encoded.md", true),
        // "Acceptedly" is another word.
        ("docs/adr/a/word.md", false),
        ("docs/adr/a/later.md", false),
        ("docs/adr/a/heading.md", false),
        ("docs/adr/a/page.txt", false),
        ("docs/other.md", false),
        ("docs/adr/a/unreadable.md", false),
    ] {
        assert_eq!(accepted.contains(path), is_accepted, "{path}");
    }
}

#[test]
fn an_index_that_stops_reading_keeps_the_records_before() {
    let accepted = accepted("decisions/index stops at a number");
    assert!(accepted.contains("a.md"));
    assert!(!accepted.contains("c.md"));
}
