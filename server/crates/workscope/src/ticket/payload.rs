use std::ops::RangeInclusive;

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use cstore::{
    ScenarioVerificationKind, Source, TicketReview, TicketReviewItem, TicketReviewItemSource, TicketReviewItems,
    TicketReviewRequiredItem, TicketReviewScenario, TicketReviewScenarioBehavior, TicketReviewScenarioVerification,
    TicketTicketReviewStatus,
};
use jsjson::{JsStr, Object, Value};

use super::review::{ItemKey, QUESTIONS_MAX, REQUIRED_ITEMS, SCENARIOS_MAX, shown_whole};
use crate::text::atob;

/// The longest record a section carries, in characters; a longer one is left out.
const PAYLOAD_MAX: usize = 16_000;

/// How long a text of a carried record may be, in code points.
const TEXT_MAX: usize = 100_000;

/// What a review records of its ticket: its items, scenarios, missing items and questions. A section carries it in a
/// machine-readable line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PayloadRecord {
    pub items: TicketReviewItems,
    pub scenarios: Vec<TicketReviewScenario>,
    pub missing: Vec<TicketReviewRequiredItem>,
    pub questions: Vec<String>,
}

/// What a review shows on its ticket: its verdict and its record.
#[derive(Clone, Debug, PartialEq)]
pub struct Shown {
    pub status: TicketTicketReviewStatus,
    pub record: PayloadRecord,
}

impl From<&TicketReview> for Shown {
    fn from(review: &TicketReview) -> Shown {
        Shown {
            status: review.status,
            record: PayloadRecord {
                items: review.items.clone(),
                scenarios: review.scenarios.clone(),
                missing: review.missing.clone(),
                questions: review.questions.clone(),
            },
        }
    }
}

/// The machine-readable line of a review's section: the record as JSON in a fixed member order, as unpadded base64url.
/// None when anything the section shows had to be cut, or the line is longer than 16,000 characters: such a section is
/// no basis for recovering the review, as what it shows is not all that was reviewed.
pub fn payload(record: &PayloadRecord) -> Option<String> {
    if !is_shown_whole(record) {
        return None;
    }
    let line = BASE64_URL_SAFE_NO_PAD.encode(record_json(record).to_json());
    (line.len() <= PAYLOAD_MAX).then_some(line)
}

/// Whether every text the record shows on its ticket fits as it is, and all its scenarios and questions do.
fn is_shown_whole(record: &PayloadRecord) -> bool {
    record.scenarios.len() <= SCENARIOS_MAX
        && record.questions.len() <= QUESTIONS_MAX
        && ItemKey::ALL.into_iter().filter_map(|key| key.of(&record.items)).all(|item| shown_whole(&item.text))
        && record.questions.iter().all(|question| shown_whole(question))
        && record.scenarios.iter().all(|scenario| {
            [&scenario.criterion, &scenario.input, &scenario.expected_outcome, &scenario.verification.detail]
                .into_iter()
                .all(|text| shown_whole(text))
        })
}

fn record_json(record: &PayloadRecord) -> Object {
    let items: Object = ItemKey::ALL
        .into_iter()
        .map(|key| {
            let item = key
                .of(&record.items)
                .map(|item| Object::new().with("text", &item.text).with("source", item.source.as_str()));
            (key.as_str(), Value::or_null(item))
        })
        .collect();
    Object::new()
        .with("items", items)
        .with("scenarios", record.scenarios.iter().map(scenario_json).collect::<Value>())
        .with("missing", record.missing.iter().map(|item| item.as_str()).collect::<Value>())
        .with("questions", record.questions.iter().collect::<Value>())
}

fn scenario_json(scenario: &TicketReviewScenario) -> Object {
    let verification = Object::new()
        .with("source", scenario.verification.source.as_str())
        .with("kind", scenario.verification.kind.as_str())
        .with("detail", &scenario.verification.detail);
    Object::new()
        .with("id", &scenario.id)
        .with("criterion", &scenario.criterion)
        .with("input", &scenario.input)
        .with("expectedOutcome", &scenario.expected_outcome)
        .with("behavior", Value::or_null(scenario.behavior.map(|behavior| behavior.as_str())))
        .with("source", scenario.source.as_str())
        .with("verification", verification)
}

/// The record a section's machine-readable line holds. None when it does not read as one or contradicts the verdict: a
/// pass states the intent and goal and asks nothing, a failure asks and names as missing only items it lacks. The line
/// is base64url as `atob` tolerates it, then strict UTF-8 whose leading byte order mark is dropped, then JSON holding
/// exactly the record's members within their bounds.
pub fn read_payload(status: TicketTicketReviewStatus, line: &str) -> Option<PayloadRecord> {
    if line.encode_utf16().count() > PAYLOAD_MAX {
        return None;
    }
    let json = String::from_utf8(atob(&line.replace('-', "+").replace('_', "/"))?).ok()?;
    let record = read_record(&jsjson::parse(json.strip_prefix('\u{FEFF}').unwrap_or(&json)).ok()?)?;
    let lacks = |item: &TicketReviewRequiredItem| ItemKey::from(*item).of(&record.items).is_none();
    let consistent = match status {
        TicketTicketReviewStatus::Passed => {
            !REQUIRED_ITEMS.iter().any(lacks) && record.missing.is_empty() && record.questions.is_empty()
        }
        TicketTicketReviewStatus::Failed => !record.questions.is_empty() && record.missing.iter().all(lacks),
    };
    consistent.then_some(record)
}

fn read_record(value: &Value) -> Option<PayloadRecord> {
    let record = exactly(value, &["items", "scenarios", "missing", "questions"])?;
    Some(PayloadRecord {
        items: read_items(record.member("items"))?,
        scenarios: read_list(record.member("scenarios"), SCENARIOS_MAX, read_scenario)?,
        missing: read_list(record.member("missing"), REQUIRED_ITEMS.len(), |item| {
            one_of(item, TicketReviewRequiredItem::parse)
        })?,
        questions: read_list(record.member("questions"), QUESTIONS_MAX, |question| {
            read_text(question, 1..=TEXT_MAX)
        })?,
    })
}

fn read_items(value: &Value) -> Option<TicketReviewItems> {
    let items = exactly(value, &["intent", "goal", "kpi", "tension"])?;
    let item = |key: ItemKey| read_nullable(items.member(key.as_str()), read_item);
    Some(TicketReviewItems {
        intent: item(ItemKey::Intent)?,
        goal: item(ItemKey::Goal)?,
        kpi: item(ItemKey::Kpi)?,
        tension: item(ItemKey::Tension)?,
    })
}

fn read_item(value: &Value) -> Option<TicketReviewItem> {
    let item = exactly(value, &["text", "source"])?;
    Some(TicketReviewItem {
        text: read_text(item.member("text"), 1..=TEXT_MAX)?,
        source: one_of(item.member("source"), TicketReviewItemSource::parse)?,
    })
}

fn read_scenario(value: &Value) -> Option<TicketReviewScenario> {
    let scenario =
        exactly(value, &["id", "criterion", "input", "expectedOutcome", "behavior", "source", "verification"])?;
    let verification = exactly(scenario.member("verification"), &["source", "kind", "detail"])?;
    Some(TicketReviewScenario {
        id: read_text(scenario.member("id"), 1..=200)?,
        criterion: read_text(scenario.member("criterion"), 0..=TEXT_MAX)?,
        input: read_text(scenario.member("input"), 0..=TEXT_MAX)?,
        expected_outcome: read_text(scenario.member("expectedOutcome"), 0..=TEXT_MAX)?,
        behavior: read_nullable(scenario.member("behavior"), |behavior| {
            one_of(behavior, TicketReviewScenarioBehavior::parse)
        })?,
        source: one_of(scenario.member("source"), Source::parse)?,
        verification: TicketReviewScenarioVerification {
            source: one_of(verification.member("source"), Source::parse)?,
            kind: one_of(verification.member("kind"), ScenarioVerificationKind::parse)?,
            detail: read_text(verification.member("detail"), 0..=TEXT_MAX)?,
        },
    })
}

/// The value as an object when it has exactly these members.
fn exactly<'a>(value: &'a Value, members: &[&str]) -> Option<&'a Object> {
    value.as_object().filter(|object| object.len() == members.len() && members.iter().all(|key| object.has(*key)))
}

fn read_list<T>(value: &Value, max: usize, read: impl Fn(&Value) -> Option<T>) -> Option<Vec<T>> {
    value.as_array().filter(|entries| entries.len() <= max)?.iter().map(read).collect()
}

/// Reads a member that may be null; the outer None is an unreadable one.
fn read_nullable<T>(value: &Value, read: impl Fn(&Value) -> Option<T>) -> Option<Option<T>> {
    if value.is_null() { Some(None) } else { read(value).map(Some) }
}

/// The value as a text whose length in code points lies in the bounds.
fn read_text(value: &Value, bounds: RangeInclusive<usize>) -> Option<String> {
    let text = value.as_js()?;
    bounds.contains(&text.code_points().count()).then(|| text.well_formed().into_owned())
}

fn one_of<T>(value: &Value, parse: impl Fn(&str) -> Option<T>) -> Option<T> {
    value.as_js().and_then(JsStr::to_str).and_then(parse)
}
