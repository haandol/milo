use cstore::TicketTicketReviewStatus::{Failed, Passed};
use cstore::{
    ScenarioVerificationKind, Source, TicketReviewItems, TicketReviewRequiredItem, TicketReviewScenario,
    TicketReviewScenarioBehavior, TicketReviewScenarioVerification, TicketReviewSection,
};
use workscope::ticket::*;

use super::{scenario, short_items, stated, supplemented};

const SEAL: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn shown() -> Shown {
    let record = PayloadRecord { items: short_items(), scenarios: vec![scenario()], ..Default::default() };
    Shown { status: Passed, record }
}

/// The section with the record it carries.
fn written(shown: &Shown, seal: &str) -> String {
    text(section(shown, seal, payload(&shown.record).as_deref()))
}

fn text(text: jsjson::JsString) -> String {
    text.to_str().expect("no lone surrogate").to_owned()
}

fn with(body: &str, section: &str) -> String {
    text(with_section(body, section))
}

fn without(body: &str) -> String {
    text(without_section(body))
}

#[test]
fn a_section_keeps_the_persons_text_and_a_rewrite_changes_nothing() {
    let section = written(&shown(), SEAL);
    let body = "Line one\r\nLine two  \r\n";
    let once = with(body, &section);
    assert!(once.starts_with(body));
    assert_eq!(with(&once, &section), once);
    assert_eq!(without(&once), "Line one\nLine two");
}

#[test]
fn a_section_carries_the_record_it_shows() {
    let shown = shown();
    let read = read_section(with("Body.", &written(&shown, SEAL))).unwrap();
    assert_eq!((read.status, read.seal.as_str()), (Passed, SEAL));
    let payload_line = read.payload.unwrap();
    assert_eq!(read_payload(read.status, &payload_line), Some(shown.record.clone()));
    // A record that contradicts its verdict is none.
    assert_eq!(read_payload(Failed, &payload_line), None);
    let mut cut = shown.record;
    cut.items.kpi = stated(&"x".repeat(501));
    assert_eq!(payload(&cut), None);
}

#[test]
fn a_start_marker_without_an_end_is_the_persons_text() {
    let body = "Intro the person wrote.\n\n**Milo 티켓 리뷰 · 자동 작성**\n- 판정: 통과\nThe intent, added after the end line was deleted.";
    assert_eq!(without(body), body);
    assert!(with(body, &written(&shown(), SEAL)).starts_with(body));
    assert_eq!(read_section(body), None);
}

#[test]
fn a_start_line_pasted_above_milos_section_stays_the_persons_text() {
    let section = written(&shown(), SEAL);
    let person = "Intro.\n\n**Milo 티켓 리뷰 · 자동 작성**\nPerson text after a pasted start line.";
    let body = with(person, &section);
    assert!(body.starts_with(person));
    assert_eq!(without(&body), person);
    assert_eq!(with(&body, &section), body);
    let read = read_section(&body).unwrap();
    assert_eq!((read.status, read.seal.as_str()), (Passed, SEAL));
}

const PERSON: &str = "Show the shipping cost on the cart page.\n\nCustomers abandon checkout otherwise.";
const INTENT: &str = "Customers abandon checkout when shipping costs surprise them.";

/// A review as a ticket carries it: its section and what reading that gives.
struct Written {
    section: String,
    read: TicketReviewSection,
}

fn review(shown: Shown, seal: &str) -> Written {
    let payload = payload(&shown.record);
    assert!(payload.is_some());
    let section = text(section(&shown, seal, payload.as_deref()));
    Written { section, read: TicketReviewSection { status: shown.status, seal: seal.into(), payload } }
}

fn passed() -> Written {
    let goal = "Show the shipping cost on the cart page.";
    let scenario = TicketReviewScenario {
        id: "cart-shipping-cost".into(),
        criterion: "The cart shows the shipping cost before checkout.".into(),
        input: "Open the cart with one item to a domestic address.".into(),
        expected_outcome: "The cart page lists the shipping cost.".into(),
        behavior: Some(TicketReviewScenarioBehavior::Changed),
        source: Source::Supplemented,
        verification: TicketReviewScenarioVerification {
            source: Source::Supplemented,
            kind: ScenarioVerificationKind::NewTest,
            detail: "src/cart.ts cartSummary()".into(),
        },
    };
    let items = TicketReviewItems {
        intent: stated(INTENT),
        goal: stated(goal),
        kpi: supplemented("Checkout completion +3%p in 4 weeks."),
        tension: None,
    };
    let record = PayloadRecord { items, scenarios: vec![scenario], ..Default::default() };
    review(Shown { status: Passed, record }, "0123456789abcdef0123")
}

fn failed() -> Written {
    let intent = TicketReviewRequiredItem::Intent;
    let record = PayloadRecord {
        items: TicketReviewItems { goal: stated("Show the shipping cost on the cart page."), ..Default::default() },
        scenarios: vec![],
        missing: vec![intent],
        questions: vec![missing_question(intent).into()],
    };
    review(Shown { status: Failed, record }, "fedcba9876543210fedc")
}

#[test]
fn a_section_goes_at_the_end_and_replaces_the_earlier_one() {
    let (passed, failed) = (passed(), failed());
    let body = with(PERSON, &passed.section);
    assert_eq!(body, format!("{PERSON}\n\n{}", passed.section));
    assert_eq!(without(&body), PERSON);
    assert_eq!(read_section(&body), Some(passed.read));
    let body = with(&body, &failed.section);
    assert_eq!(body, format!("{PERSON}\n\n{}", failed.section));
    assert_eq!(body.matches(SECTION_START).count(), 1);
    assert_eq!(read_section(&body), Some(failed.read));
}

#[test]
fn text_after_a_section_is_kept_and_an_empty_body_is_only_the_section() {
    let passed = passed();
    let original = format!("{PERSON}\n\n{}\n\nAdded later by a person.", failed().section);
    let body = with(&original, &passed.section);
    assert_eq!(without(&body), without(&original));
    assert!(without(&original).contains("Added later by a person."));
    assert!(body.ends_with(&format!("\n\n{}", passed.section)));
    assert_eq!(read_section(&body), Some(passed.read));
    assert_eq!(with("", &passed.section), passed.section);
}

#[test]
fn a_section_pasted_below_leaves_one_section() {
    let section = passed().section;
    let body = format!("{PERSON}\n\n{section}\n\nMore detail from the person.\n\n{section}");
    let person = without(&body);
    assert!(!person.contains("Milo 티켓 리뷰") && person.contains("More detail from the person."), "{person}");
    let written = with(&body, &section);
    assert_eq!(written.matches(SECTION_START).count(), 1);
    assert!(written.contains("More detail from the person."));
    assert_eq!(with(&written, &section), written);
    assert_eq!(without(&written), person);
}

#[test]
fn an_edited_shown_item_drops_the_record() {
    let edited = passed().section.replacen(INTENT, "Grow refunds.", 1);
    let read = read_section(with(PERSON, &edited)).unwrap();
    assert_eq!((read.status, read.payload), (Passed, None));
}

#[test]
fn a_section_with_a_cut_item_carries_no_record() {
    let mut shown = shown();
    shown.record.items.intent = stated(&["Customers abandon checkout."; 30].join(" "));
    assert_eq!(payload(&shown.record), None);
    let section = written(&shown, SEAL);
    assert!(!section.contains("리뷰 기록:") && section.contains(SECTION_START), "{section}");
    let read = read_section(with(PERSON, &section)).unwrap();
    assert_eq!((read.status, read.payload), (Passed, None));
}
