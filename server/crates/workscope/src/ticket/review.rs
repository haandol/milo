use cruntime::{TicketReviewOutput, TicketReviewOutputSource};
use cstore::{
    BusinessScenario, RequestKind, TicketReviewItem, TicketReviewItemSource, TicketReviewItems,
    TicketReviewRequiredItem, TicketReviewScenario, TicketReviewScenarioVerification, TicketTicketReviewStatus,
};
use jsjson::JsString;

use crate::repeats::distinct;
use crate::text::{is_space, join_lines, one_line};

/// The label Milo puts on a ticket whose current content passed its review. It is what a person sees and filters by,
/// and with the ticket review section it is what a lost review record is recovered from; it never decides alone.
pub const REVIEW_LABEL: &str = "milo-ticket-reviewed";

/// How long one text a ticket shows may be, in UTF-16 code units.
pub(super) const ITEM_MAX: usize = 500;

/// How many scenarios a ticket shows.
pub(super) const SCENARIOS_MAX: usize = 10;

/// How many questions a ticket shows.
pub const QUESTIONS_MAX: usize = 10;

/// An item of a review: the intent and goal a ticket must state, and the KPI and tension metric the review may
/// supplement from them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKey {
    Intent,
    Goal,
    Kpi,
    Tension,
}

impl ItemKey {
    /// Every item in the order a ticket shows them.
    pub const ALL: [ItemKey; 4] = [ItemKey::Intent, ItemKey::Goal, ItemKey::Kpi, ItemKey::Tension];

    /// The item's member name in a review.
    pub const fn as_str(self) -> &'static str {
        match self {
            ItemKey::Intent => "intent",
            ItemKey::Goal => "goal",
            ItemKey::Kpi => "kpi",
            ItemKey::Tension => "tension",
        }
    }

    /// The review's item of this kind.
    pub const fn of(self, items: &TicketReviewItems) -> Option<&TicketReviewItem> {
        match self {
            ItemKey::Intent => &items.intent,
            ItemKey::Goal => &items.goal,
            ItemKey::Kpi => &items.kpi,
            ItemKey::Tension => &items.tension,
        }
        .as_ref()
    }

    /// The name the item goes by on the ticket and in the request text.
    pub(super) const fn label(self) -> &'static str {
        match self {
            ItemKey::Intent => "비즈니스 의도",
            ItemKey::Goal => "목표",
            ItemKey::Kpi => "KPI",
            ItemKey::Tension => "Tension metric",
        }
    }
}

impl From<TicketReviewRequiredItem> for ItemKey {
    fn from(item: TicketReviewRequiredItem) -> ItemKey {
        match item {
            TicketReviewRequiredItem::Intent => ItemKey::Intent,
            TicketReviewRequiredItem::Goal => ItemKey::Goal,
        }
    }
}

/// The items only the requester can give: a review never invents them, and a ticket without them does not pass.
pub(super) const REQUIRED_ITEMS: [TicketReviewRequiredItem; 2] =
    [TicketReviewRequiredItem::Intent, TicketReviewRequiredItem::Goal];

/// The question a failed review asks for a required item the ticket does not state.
pub const fn missing_question(item: TicketReviewRequiredItem) -> &'static str {
    match item {
        TicketReviewRequiredItem::Intent => {
            "티켓에 비즈니스 의도(이 변경이 왜 필요한지)가 없습니다. 티켓 본문에 적어 주세요."
        }
        TicketReviewRequiredItem::Goal => {
            "티켓에 목표(이 변경으로 무엇을 이루는지)가 없습니다. 티켓 본문에 적어 주세요."
        }
    }
}

/// The text as one line a ticket shows, cut to 500 UTF-16 code units; the cut may leave half a surrogate pair.
pub fn review_text(text: &str) -> JsString {
    js::prefix_utf16(one_line(text), ITEM_MAX)
}

/// Whether [`review_text`] shows the whole text.
pub(super) fn shown_whole(text: &str) -> bool {
    one_line(text).encode_utf16().count() <= ITEM_MAX
}

/// Whether an analysis's ticket review report can decide a verdict: there is one, and every item it claims is there
/// says something. Any other report is a malformed model answer, never a verdict, and is tried again within the
/// request's limits.
pub fn report_readable(report: Option<&TicketReviewOutput>) -> bool {
    report.is_some_and(|report| {
        let stated = |present: bool, text: &str| !present || !is_blank(text);
        let derived = |source: TicketReviewOutputSource, text: &str| source == NO_SOURCE || !is_blank(text);
        stated(report.intent.present, &report.intent.text)
            && stated(report.goal.present, &report.goal.text)
            && derived(report.kpi.source, &report.kpi.text)
            && derived(report.tension.source, &report.tension.text)
    })
}

const NO_SOURCE: TicketReviewOutputSource = TicketReviewOutputSource::TicketReviewOutputSourceNone;

fn is_blank(text: &str) -> bool {
    text.chars().all(is_space)
}

/// The items an analysis's report gives, and the required ones the ticket does not state. An intent or goal the report
/// says is not there is missing whatever text came with it, so nothing a model made up passes. No report gives no items
/// and misses nothing.
pub fn review_items(report: Option<&TicketReviewOutput>) -> (TicketReviewItems, Vec<TicketReviewRequiredItem>) {
    let Some(report) = report else { return Default::default() };
    let stated = |present: bool| present.then_some(TicketReviewItemSource::Ticket);
    let items = TicketReviewItems {
        intent: item(stated(report.intent.present), &report.intent.text),
        goal: item(stated(report.goal.present), &report.goal.text),
        kpi: item(derived_source(report.kpi.source), &report.kpi.text),
        tension: item(derived_source(report.tension.source), &report.tension.text),
    };
    let missing = REQUIRED_ITEMS.into_iter().filter(|item| ItemKey::from(*item).of(&items).is_none()).collect();
    (items, missing)
}

/// The item with the text, when it has a source and the text says something.
fn item(source: Option<TicketReviewItemSource>, text: &str) -> Option<TicketReviewItem> {
    let (source, text) = (source?, text.trim_matches(is_space));
    (!text.is_empty()).then(|| TicketReviewItem { source, text: text.to_owned() })
}

const fn derived_source(source: TicketReviewOutputSource) -> Option<TicketReviewItemSource> {
    match source {
        TicketReviewOutputSource::Ticket => Some(TicketReviewItemSource::Ticket),
        TicketReviewOutputSource::Supplemented => Some(TicketReviewItemSource::Supplemented),
        NO_SOURCE => None,
    }
}

/// Decides a ticket content's review from its analysis. It fails when the ticket lacks an item only the requester can
/// give, or when the analysis needs clarification, and then asks the analysis's uncertainties without repeats;
/// otherwise it passes and asks nothing. The analysis's classification decides where a pass goes next.
pub fn verdict(
    missing: &[TicketReviewRequiredItem],
    kind: RequestKind,
    uncertainties: &[String],
) -> (TicketTicketReviewStatus, Vec<String>) {
    if missing.is_empty() && kind != RequestKind::Clarification {
        return (TicketTicketReviewStatus::Passed, Vec::new());
    }
    (TicketTicketReviewStatus::Failed, distinct(uncertainties.iter().cloned()))
}

/// The required scenarios of an accepted analysis as a review keeps them: the success condition, its behavior marking
/// and its check method before the merge, without the evidence.
pub fn review_scenarios(scenarios: &[BusinessScenario]) -> Vec<TicketReviewScenario> {
    scenarios
        .iter()
        .map(|scenario| TicketReviewScenario {
            id: scenario.id.clone(),
            criterion: scenario.criterion.clone(),
            input: scenario.input.clone(),
            expected_outcome: scenario.expected_outcome.clone(),
            behavior: scenario.behavior,
            source: scenario.source,
            verification: TicketReviewScenarioVerification {
                source: scenario.verification.source,
                kind: scenario.verification.kind,
                detail: scenario.verification.detail.clone(),
            },
        })
        .collect()
}

/// Whether the scenarios of a later analysis keep the ones a recorded review fixed: as many, and each fixed one
/// unchanged among them. A re-analysis cannot move the success conditions a ticket shows.
pub fn scenarios_kept(fixed: &[TicketReviewScenario], scenarios: &[TicketReviewScenario]) -> bool {
    scenarios.len() == fixed.len() && fixed.iter().all(|scenario| scenarios.contains(scenario))
}

/// Appends a review's items to a request's text for its code work: business meaning the requester stated or the review
/// supplemented, marked as such, never authority. Without a review the text is unchanged. The success conditions travel
/// with the analysis.
pub fn request_with_review(body: &str, items: Option<&TicketReviewItems>) -> JsString {
    let Some(items) = items else { return body.into() };
    let mut lines = vec![body.trim_end_matches(is_space).into(), "".into(), "## 티켓 리뷰 (Milo)".into()];
    lines.extend(item_lines(items));
    join_lines(&lines)
}

/// One line for each item there is, marked as stated by the ticket or supplemented by the review.
pub(super) fn item_lines(items: &TicketReviewItems) -> impl Iterator<Item = JsString> {
    ItemKey::ALL.into_iter().filter_map(|key| {
        let item = key.of(items)?;
        let source = match item.source {
            TicketReviewItemSource::Ticket => "명시",
            TicketReviewItemSource::Supplemented => "보완",
        };
        Some(shown_line(&format!("- {} ({source}): ", key.label()), &item.text))
    })
}

/// A line of a review: the label, then the text as a ticket shows it.
pub(super) fn shown_line(label: &str, text: &str) -> JsString {
    let mut line = JsString::from(label);
    line.push_str(review_text(text));
    line
}
