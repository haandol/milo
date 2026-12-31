//! A passed and a failed ticket review, with the section each writes.

use cstore::{
    ScenarioVerificationKind, Source, TicketReviewItem, TicketReviewItemSource, TicketReviewItems,
    TicketReviewRequiredItem, TicketReviewScenario, TicketReviewScenarioBehavior, TicketReviewScenarioVerification,
    TicketReviewSection, TicketTicketReviewStatus,
};
use jsjson::JsString;
use workscope::ticket::{PayloadRecord, Shown, missing_question, payload, section};

pub struct Review {
    shown: Shown,
    seal: &'static str,
}

fn item(text: &str, source: TicketReviewItemSource) -> Option<TicketReviewItem> {
    Some(TicketReviewItem { text: text.into(), source })
}

pub fn passed() -> Review {
    let verification = TicketReviewScenarioVerification {
        detail: "src/cart.ts cartSummary()".into(),
        ..TicketReviewScenarioVerification::new(ScenarioVerificationKind::NewTest, Source::Supplemented)
    };
    let scenario = TicketReviewScenario {
        id: "cart-shipping-cost".into(),
        criterion: "The cart shows the shipping cost before checkout.".into(),
        input: "Open the cart with one item to a domestic address.".into(),
        expected_outcome: "The cart page lists the shipping cost.".into(),
        behavior: Some(TicketReviewScenarioBehavior::Changed),
        ..TicketReviewScenario::new(Source::Supplemented, verification)
    };
    let items = TicketReviewItems {
        intent: item(
            "Customers abandon checkout when shipping costs surprise them.",
            TicketReviewItemSource::Ticket,
        ),
        goal: item("Show the shipping cost on the cart page.", TicketReviewItemSource::Ticket),
        kpi: item("Checkout completion +3%p in 4 weeks.", TicketReviewItemSource::Supplemented),
        tension: None,
    };
    let record = PayloadRecord { items, scenarios: vec![scenario], ..PayloadRecord::default() };
    Review { shown: Shown { status: TicketTicketReviewStatus::Passed, record }, seal: "0123456789abcdef0123" }
}

pub fn failed() -> Review {
    let goal = item("Show the shipping cost on the cart page.", TicketReviewItemSource::Ticket);
    let record = PayloadRecord {
        items: TicketReviewItems { goal, ..TicketReviewItems::default() },
        missing: vec![TicketReviewRequiredItem::Intent],
        questions: vec![missing_question(TicketReviewRequiredItem::Intent).into()],
        ..PayloadRecord::default()
    };
    Review { shown: Shown { status: TicketTicketReviewStatus::Failed, record }, seal: "fedcba9876543210fedc" }
}

impl Review {
    /// The machine-readable record, which every review here has.
    fn payload(&self) -> String {
        payload(&self.shown.record).unwrap()
    }

    pub fn section(&self) -> JsString {
        section(&self.shown, self.seal, Some(&self.payload()))
    }

    /// What is read back from the section.
    pub fn read(&self) -> TicketReviewSection {
        TicketReviewSection { payload: Some(self.payload()), seal: self.seal.into(), status: self.shown.status }
    }
}
