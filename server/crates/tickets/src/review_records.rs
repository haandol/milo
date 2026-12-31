//! What a ticket review is recorded and recognized by: the digest of the reviewed content, the id of its one record,
//! the seal of the section Milo writes, and the record itself.

use base::Result;
use cstore::{
    TicketReviewBasis, TicketReviewItem, TicketReviewItems, TicketReviewScenario, TicketTicketReviewStatus,
    WorkRequest,
};
use ctx::Ctx;
use jsjson::{JsStr, JsString, Object, Value, obj};
use platform::{Context, hash};
use workscope::ticket::{ItemKey, PayloadRecord, Shown};

/// The characters a digest, an id and a seal keep of their hash.
const SHORT_HASH: usize = 32;

fn short(mut hash: String) -> String {
    hash.truncate(SHORT_HASH);
    hash
}

/// The digest a ticket content is reviewed by: its title and its body without Milo's ticket review section.
pub fn ticket_review_digest(title: impl AsRef<JsStr>, body: impl AsRef<JsStr>) -> String {
    short(hash(obj! { "title" => JsString::from(title.as_ref()), "body" => JsString::from(body.as_ref()) }))
}

/// The id of the one review record of a ticket's content, whichever input revision carries it. The ids have a namespace
/// of their own: records of another shape were once kept under `{ ticketReview, digest }` and are never read.
pub fn ticket_review_id(logical_key: &str, digest: &str) -> String {
    short(hash(obj! { "ticketReviewOfAnalysis" => logical_key, "digest" => digest }))
}

/// What a review's seal binds: the reviewed content, the verdict, the record its section carries and the ticket.
#[derive(Clone, Copy, Debug)]
pub struct Sealed<'a> {
    pub digest: &'a str,
    pub status: TicketTicketReviewStatus,
    /// The section's machine-readable line, when it carries one.
    pub payload: Option<&'a str>,
    pub connection_id: &'a str,
    pub object_id: &'a str,
    pub project_id: &'a str,
}

/// The seal Milo writes into a ticket's review section. It is keyed by the installation's data key, so it matches no
/// section a person made, none whose verdict or record was edited, and none Milo wrote for other content or another
/// ticket.
pub fn ticket_review_seal(context: &Context, sealed: Sealed<'_>) -> String {
    let bound = obj! {
        "digest" => sealed.digest,
        "status" => sealed.status.as_str(),
        "payload" => Value::or_null(sealed.payload),
        "connectionId" => sealed.connection_id,
        "objectId" => sealed.object_id,
        "projectId" => sealed.project_id,
    };
    short(context.store.fingerprint("ticket-review", &bound.to_json()))
}

/// What a ticket request's review is about: its title and the body it was taken in with, recorded answers aside.
pub fn ticket_review_content(request: &WorkRequest) -> (&str, &str) {
    (&request.title, request.source_body.as_ref().unwrap_or(&request.body))
}

/// A ticket request's content as its review record names it.
pub(crate) struct Reviewed {
    pub digest: String,
    /// The id of the content's one review record.
    pub id: String,
}

impl Reviewed {
    pub fn of(request: &WorkRequest) -> Reviewed {
        let (title, body) = ticket_review_content(request);
        let digest = ticket_review_digest(title, body);
        Reviewed { id: ticket_review_id(&request.logical_key, &digest), digest }
    }
}

/// The review with the project's secrets removed from every text, as from every model output Milo keeps: each item, each
/// scenario's criterion, input, expected outcome and check method detail, and the questions.
pub fn redacted_review(redact: impl Fn(&str) -> String, review: &PayloadRecord) -> PayloadRecord {
    let item = |item: &Option<TicketReviewItem>| {
        item.as_ref().map(|item| TicketReviewItem { text: redact(&item.text), source: item.source })
    };
    let scenario = |scenario: &TicketReviewScenario| {
        let mut scenario = scenario.clone();
        let texts = [
            &mut scenario.criterion,
            &mut scenario.input,
            &mut scenario.expected_outcome,
            &mut scenario.verification.detail,
        ];
        for text in texts {
            *text = redact(text);
        }
        scenario
    };
    PayloadRecord {
        items: TicketReviewItems {
            intent: item(&review.items.intent),
            goal: item(&review.items.goal),
            kpi: item(&review.items.kpi),
            tension: item(&review.items.tension),
        },
        scenarios: review.scenarios.iter().map(scenario).collect(),
        missing: review.missing.clone(),
        questions: review.questions.iter().map(|question| redact(question)).collect(),
    }
}

/// Where a review came from.
pub(crate) struct Origin<'a> {
    pub basis: TicketReviewBasis,
    /// The connection the ticket came through; empty once it is gone.
    pub connection_id: &'a str,
    /// The analysis that reviewed the content.
    pub run_id: Option<&'a str>,
    /// When Milo's label counts as confirmed on the ticket.
    pub label_confirmed_at: Option<i64>,
}

/// The record of a review of the request's content, its texts without the project's secrets.
pub(crate) async fn review_object(
    ctx: &Ctx,
    context: &Context,
    request: &WorkRequest,
    reviewed: &Reviewed,
    shown: &Shown,
    origin: Origin<'_>,
) -> Result<Object> {
    let entity = context.entity(&request.project_id, &reviewed.id);
    let redactor = context.store.redactor(ctx, &request.project_id).await?;
    let review = redacted_review(|text| redactor.redact(text), &shown.record);
    let items: Object = ItemKey::ALL
        .into_iter()
        .map(|key| (key.as_str(), Value::or_null(key.of(&review.items).map(item_object))))
        .collect();
    Ok(entity
        .object()
        .with("logicalKey", &request.logical_key)
        .with("connectionId", origin.connection_id)
        .with("objectId", &request.source.object_id)
        .with("digest", &reviewed.digest)
        .with("status", shown.status.as_str())
        .with("items", items)
        .with("scenarios", review.scenarios.iter().map(scenario_object).collect::<Value>())
        .with("missing", review.missing.iter().map(|item| item.as_str()).collect::<Value>())
        .with("questions", &*review.questions)
        .with("basis", origin.basis.as_str())
        .with("runId", Value::or_null(origin.run_id))
        .with("labelConfirmedAt", Value::or_null(origin.label_confirmed_at))
        .with("withdrawnAt", Value::Null))
}

fn item_object(item: &TicketReviewItem) -> Object {
    obj! { "text" => &item.text, "source" => item.source.as_str() }
}

fn scenario_object(scenario: &TicketReviewScenario) -> Object {
    let verification = obj! {
        "source" => scenario.verification.source.as_str(),
        "kind" => scenario.verification.kind.as_str(),
        "detail" => &scenario.verification.detail,
    };
    obj! {
        "id" => &scenario.id,
        "criterion" => &scenario.criterion,
        "input" => &scenario.input,
        "expectedOutcome" => &scenario.expected_outcome,
        "behavior" => Value::or_null(scenario.behavior.map(|behavior| behavior.as_str())),
        "source" => scenario.source.as_str(),
        "verification" => verification,
    }
}
