//! What the adapters share: reading a tracker's times, documents and labels into an event, the tickets a re-read asked for,
//! and the one Milo comment of a ticket.

use std::collections::HashSet;

use async_trait::async_trait;
use base::Result;
use connectors::values::{provider_identifier, provider_url, string};
use cstore::{ProfileFactoryTrackerStates, TicketStatusRecordStage};
use domain::{Code, ensure};
use events::{TicketEvent, iso_time};
use jsjson::{JsStr, JsString, Object, Value};
use workscope::ticket::normalize_labels;

/// A tracker's time in milliseconds since the epoch: a number as it is, or a text that is read. One that reads as no time
/// is `provider_unavailable`.
pub fn timestamp(value: &Value) -> Result<f64> {
    let time = match value {
        Value::Number(time) => *time,
        text => js::date_parse(&string(text)?.well_formed()),
    };
    ensure(time.is_finite(), Code::ProviderUnavailable)?;
    Ok(time)
}

/// A ticket's creation time, when the tracker gives a readable one; the order of work treats a missing one as the newest.
pub fn created_time(value: &Value) -> Option<f64> {
    let time = js::date_parse(&value.as_js()?.well_formed());
    (time.is_finite() && time >= 0.0).then_some(time)
}

/// The text of a tracker's document: a string as it is, a list's items one per line, an object's `text`, or else the text
/// of its `content`. Anything else is empty.
pub fn plain_document(value: &Value) -> JsString {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => {
            let mut lines = JsString::new();
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    lines.push_str("\n");
                }
                lines.push_str(plain_document(item));
            }
            lines
        }
        Value::Object(node) => plain_node(node),
        _ => JsString::new(),
    }
}

/// The [`plain_document`] of an object.
pub fn plain_node(node: &Object) -> JsString {
    node.string("text").map_or_else(|| plain_document(node.member("content")), ToOwned::to_owned)
}

/// The label names of a tracker's list, whose items are names or objects with a `name`: each cut to 200 UTF-16 code units,
/// normalized, and at most 100 of them.
pub fn labels_of(value: &Value) -> Vec<String> {
    let names = value.as_array().unwrap_or_default().iter().filter_map(|item| match item {
        Value::String(name) => Some(short(name)),
        item => item.member("name").as_js().map(short),
    });
    let mut labels = normalize_labels(&names.collect::<Vec<_>>());
    labels.truncate(100);
    labels
}

/// A name a tracker gives, cut to 200 UTF-16 code units; None for a blank one and for what is no string.
pub fn name_or_none(value: &Value) -> Option<String> {
    value.as_js().filter(|name| !name.trim().is_empty()).map(short)
}

fn short(name: impl AsRef<JsStr>) -> String {
    js::prefix_utf16(name, 200).well_formed().into_owned()
}

/// The event an adapter read, with its link checked as one a browser may follow and with its change time as its revision.
/// An event without an object id, a title or a finite change time is `provider_unavailable`.
pub fn normalized(event: TicketEvent) -> Result<TicketEvent> {
    let is_complete = !event.object_id.is_empty() && !event.title.is_empty() && event.occurred_at.is_finite();
    ensure(is_complete, Code::ProviderUnavailable)?;
    let url = event.url.map(|url| provider_url(&url.into())).transpose()?;
    Ok(TicketEvent { url, revision: iso_time(event.occurred_at)?, ..event })
}

/// How many object ids go into one read at most.
pub const FETCH_BATCH: usize = 50;

/// Only the tickets that were asked for.
pub fn wanted(ids: &[String], mut read: Vec<TicketEvent>) -> Vec<TicketEvent> {
    let ids: HashSet<&str> = ids.iter().map(String::as_str).collect();
    read.retain(|event| ids.contains(event.object_id.as_str()));
    read
}

/// Whether an id is a number, as GitHub's and Jira's are.
pub fn is_number(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

/// The state the factory definition names for a stage.
pub fn named_state(states: &ProfileFactoryTrackerStates, stage: TicketStatusRecordStage) -> Option<&str> {
    let name = match stage {
        TicketStatusRecordStage::Started => &states.started,
        TicketStatusRecordStage::Review => &states.review,
        TicketStatusRecordStage::Done => &states.done,
        TicketStatusRecordStage::TicketReviewed => &states.ticket_reviewed,
    };
    name.as_deref().filter(|name| !name.is_empty())
}

/// Whether a state's name says that work is in review.
pub fn names_review(state: &str) -> bool {
    state.to_ascii_lowercase().contains("review")
}

/// The id of what the tracker just created. It is there whatever the answer names, so an answer without an id is
/// `outcome_unknown`; a comment is found again by its marker and a label by its name.
pub fn posted_id(id: &Value) -> Result<String> {
    provider_identifier(id).map_err(|_| Code::OutcomeUnknown.error())
}

/// The requests behind the one Milo comment of a ticket.
#[async_trait]
pub trait MarkedComment: Sync {
    /// Whether a remembered id has the form of the tracker's comment ids; one that has not is looked for again.
    fn accepts(&self, _id: &str) -> bool {
        true
    }

    /// The id of the credential's own comment that carries the marker.
    async fn find(&self) -> Result<Option<String>>;

    /// Replaces the comment's body; false when the comment is gone.
    async fn update(&self, id: &str) -> Result<bool>;

    /// Posts a new comment and answers its id.
    async fn create(&self) -> Result<String>;
}

/// Keeps one Milo comment on a ticket and answers its id. The remembered comment is updated in place. When its id is lost or
/// it is gone, the credential's own marked one is, which a post without a clear answer may have left; only without one is a
/// comment posted. The update of a comment that is still there was refused, which is a `conflict`.
pub async fn upsert(comment: &dyn MarkedComment, remembered: Option<&str>) -> Result<String> {
    let remembered = remembered.filter(|id| !id.is_empty() && comment.accepts(id));
    if let Some(id) = remembered
        && comment.update(id).await?
    {
        return Ok(id.to_owned());
    }
    if let Some(id) = comment.find().await?.filter(|id| !id.is_empty()) {
        ensure(remembered != Some(id.as_str()), Code::Conflict)?;
        if comment.update(&id).await? {
            return Ok(id);
        }
    }
    comment.create().await
}
