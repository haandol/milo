//! The ticket review's section and label on an issue.

use async_trait::async_trait;
use base::Result;
use connectors::values::{WrongShape, child, objects};
use cstore::EventConnection;
use ctx::Ctx;
use domain::normalize_name;
use events::{Credential, LabelChange, TicketReviewOutcome, TicketReviewWrite, TicketReviewer, Unchanged};
use http::Method;
use jsjson::{JsStr, JsString, Object, Value, arr, obj};
use workscope::ticket::{REVIEW_LABEL, SECTION_END, SECTION_START, plain_line};

use super::write::{lines, paragraph};
use super::{Jira, issue_path};
use crate::tracker::plain_node;

/// Whether a node of a document reads as this line.
fn reads_as(node: &Object, line: &str) -> bool {
    plain_line(&plain_node(node).well_formed()) == line
}

/// The nodes of a description with `section` as Milo's one review section, one paragraph per line, at the end. As in plain
/// text, a section runs from a node that reads as the start marker through the next node that reads as the end marker.
/// Every such block goes. A start marker with no end of its own opens none, whether nothing ends after it or another start
/// marker comes first, as when a person pastes a start line above Milo's section. The person's nodes are kept as they are.
fn with_section(nodes: &[&Object], section: &JsStr) -> Value {
    let mut written = Vec::new();
    let mut open = None;
    for node in nodes {
        if reads_as(node, SECTION_START) {
            open = Some(written.len());
        }
        if reads_as(node, SECTION_END)
            && let Some(start) = open.take()
        {
            written.truncate(start);
        } else {
            written.push(Value::from(*node));
        }
    }
    written.extend(lines(section).into_iter().map(|line| section_line(line).into()));
    Value::Array(written)
}

/// A line of the section as a paragraph; one wrapped in Markdown bold becomes bold text.
fn section_line(line: &JsStr) -> Object {
    let bold = line.strip_prefix("**").and_then(|rest| rest.strip_suffix("**"));
    match bold
        .filter(|text| !text.is_empty() && !["\r", "\u{2028}", "\u{2029}"].iter().any(|end| text.contains(*end)))
    {
        Some(text) => {
            let text = obj! { "type" => "text", "text" => text, "marks" => [obj! { "type" => "strong" }] };
            obj! { "type" => "paragraph", "content" => [text] }
        }
        None => paragraph(line),
    }
}

/// The description with the section as its one review section; None when it holds that already.
fn reviewed(description: Option<&Object>, section: &JsString) -> Result<Option<Object>, WrongShape> {
    let nodes = match description.map(|description| description.member("content")) {
        Some(content @ Value::Array(_)) => objects(content)?,
        _ => Vec::new(),
    };
    let content = with_section(&nodes, section);
    let is_there = nodes.into_iter().collect::<Value>().to_json() == content.to_json();
    if is_there {
        return Ok(None);
    }
    let mut document = obj! { "type" => "doc", "version" => 1 };
    for (key, value) in description.into_iter().flat_map(Object::iter) {
        document.set(key, value);
    }
    Ok(Some(document.with("content", content)))
}

/// The edit that puts the ticket review label on the issue or takes it off, in every spelling it has there; None when the
/// issue is as wanted.
fn label_edit(change: LabelChange, labels: &Value) -> Option<Object> {
    let is_review_label =
        |label: &&Value| label.as_js().is_some_and(|name| normalize_name(&name.well_formed()) == REVIEW_LABEL);
    let carried: Vec<&Value> = labels.as_array().unwrap_or_default().iter().filter(is_review_label).collect();
    let changes = match change {
        LabelChange::Add if carried.is_empty() => arr![obj! { "add" => REVIEW_LABEL }],
        LabelChange::Remove if !carried.is_empty() => {
            carried.into_iter().map(|name| obj! { "remove" => name }).collect()
        }
        _ => return None,
    };
    Some(obj! { "labels" => changes })
}

#[async_trait]
impl TicketReviewer for Jira {
    /// Reads the issue and, while it still holds the reviewed content, keeps Milo's ticket review section at the end of
    /// its description and puts the ticket review label on or takes it off, in one edit. Jira's labels are free-form, so
    /// adding needs none made beforehand. A description or label that already is as wanted is not written again.
    async fn ticket_review(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        let path = issue_path(&input.object_id)?;
        let api = self.api(ctx, connection, credential);
        let read = api.read(&format!("{path}?fields=summary,description,labels")).await?;
        let fields = child(&read, "fields")?;
        let description = match fields.member("description") {
            Value::Object(description) => Some(description),
            Value::Array(_) => return Err(WrongShape.into()),
            _ => None,
        };
        let body = description.map(plain_node).unwrap_or_default();
        if !unchanged(&fields.text("summary"), &body.well_formed()) {
            return Ok(TicketReviewOutcome::Skipped);
        }

        let mut edit = Object::new();
        if let Some(section) = &input.section
            && let Some(description) = reviewed(description, section)?
        {
            edit.set("fields", obj! { "description" => description });
        }
        if let Some(labels) = input.label.and_then(|change| label_edit(change, fields.member("labels"))) {
            edit.set("update", labels);
        }
        if !edit.is_empty() {
            api.write(Method::PUT, &path, edit).await?;
        }
        Ok(TicketReviewOutcome::Written)
    }
}
