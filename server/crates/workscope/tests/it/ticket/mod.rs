//! The rules for tracker tickets.

mod causes;
mod policy;
mod recorded;
mod review;
mod section;

use cstore::{
    ScenarioVerificationKind, Source, TicketReviewItem, TicketReviewItemSource, TicketReviewItems,
    TicketReviewScenario, TicketReviewScenarioBehavior, TicketReviewScenarioVerification,
};

fn texts(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

fn stated(text: &str) -> Option<TicketReviewItem> {
    Some(TicketReviewItem { source: TicketReviewItemSource::Ticket, text: text.into() })
}

fn supplemented(text: &str) -> Option<TicketReviewItem> {
    Some(TicketReviewItem { source: TicketReviewItemSource::Supplemented, text: text.into() })
}

fn short_items() -> TicketReviewItems {
    TicketReviewItems { intent: stated("i"), goal: stated("g"), kpi: supplemented("k"), tension: None }
}

fn scenario() -> TicketReviewScenario {
    TicketReviewScenario {
        id: "s".into(),
        criterion: "c".into(),
        input: "in".into(),
        expected_outcome: "out".into(),
        behavior: Some(TicketReviewScenarioBehavior::Changed),
        source: Source::Request,
        verification: TicketReviewScenarioVerification {
            source: Source::Request,
            kind: ScenarioVerificationKind::NewTest,
            detail: "src/a.ts".into(),
        },
    }
}
