//! Milo's comment on an issue and the workflow transitions of its stages.

use async_trait::async_trait;
use base::Result;
use connectors::providerhttp::Options;
use connectors::source::Authority;
use connectors::values::{WrongShape, child, objects, provider_identifier, text};
use cstore::{EventConnection, EventConnectionWriteAccessState, Nullable, TicketStatusRecordStage};
use ctx::Ctx;
use events::{BeforeTransition, Credential, TicketAccess, TicketWrite, TicketWriteOutcome, TicketWriter};
use http::Method;
use js::{encode_uri_component, strict_equal, to_lower_case};
use jsjson::{JsStr, JsString, Object, Value, arr, obj};

use super::{Jira, issue_path, project};
use crate::api::Api;
use crate::tracker::{MarkedComment, is_number, named_state, names_review, plain_document, posted_id, upsert};

/// The lines of a text.
pub fn lines(text: &JsStr) -> Vec<&JsStr> {
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(end) = rest.find("\n") {
        lines.push(rest.slice_bytes(0, end));
        rest = rest.slice_bytes(end + 1, rest.byte_len());
    }
    lines.push(rest);
    lines
}

/// A line as a paragraph of an Atlassian document; an empty line is an empty paragraph.
pub fn paragraph(line: &JsStr) -> Object {
    let content = if line.is_empty() { arr![] } else { arr![obj! { "type" => "text", "text" => line }] };
    obj! { "type" => "paragraph", "content" => content }
}

/// The body of a request that writes a comment: an Atlassian document of one paragraph per line.
fn comment_body(text: &JsString) -> Object {
    let content: Value = lines(text).into_iter().map(paragraph).collect();
    obj! { "body" => obj! { "type" => "doc", "version" => 1, "content" => content } }
}

struct Comment<'a> {
    api: &'a Api<'a>,
    issue: &'a str,
    input: &'a TicketWrite,
}

#[async_trait]
impl MarkedComment for Comment<'_> {
    fn accepts(&self, id: &str) -> bool {
        is_number(id)
    }

    async fn find(&self) -> Result<Option<String>> {
        let user = self.api.read("/rest/api/3/myself").await?;
        let listed = self.api.read(&format!("{}/comment?maxResults=100", self.issue)).await?;
        for comment in objects(listed.member("comments"))? {
            let author = child(comment, "author")?;
            let is_own = strict_equal(author.member("accountId"), user.member("accountId"));
            if is_own && plain_document(comment.member("body")).contains(&self.input.marker) {
                return provider_identifier(comment.member("id")).map(Some);
            }
        }
        Ok(None)
    }

    async fn update(&self, id: &str) -> Result<bool> {
        self.api.update(Method::PUT, &format!("{}/comment/{id}", self.issue), comment_body(&self.input.body)).await
    }

    async fn create(&self) -> Result<String> {
        let path = format!("{}/comment", self.issue);
        let created = self.api.write(Method::POST, &path, comment_body(&self.input.body)).await?;
        posted_id(created.member("id"))
    }
}

/// The status a stage moves an issue to.
struct Destination {
    stage: TicketStatusRecordStage,
    /// The status the factory definition names for the stage, in lower case. Without one it is any status of the stage's
    /// category, and for the review stage one whose name says so.
    named: Option<String>,
}

impl Destination {
    fn is(&self, status: &Object) -> Result<bool, WrongShape> {
        let name = js::string(status.member("name"));
        let name = name.well_formed();
        if let Some(named) = &self.named {
            return Ok(to_lower_case(&name) == *named);
        }
        let category = if self.stage == TicketStatusRecordStage::Done { "done" } else { "indeterminate" };
        let is_category = child(status, "statusCategory")?.string("key").is_some_and(|key| *key == category);
        Ok(is_category && (self.stage != TicketStatusRecordStage::Review || names_review(&name)))
    }

    /// The transition into the status, among those the issue's workflow allows now.
    fn transition<'a>(&self, transitions: &[&'a Object]) -> Result<Option<&'a Object>, WrongShape> {
        for transition in transitions {
            if self.is(child(transition, "to")?)? {
                return Ok(Some(transition));
            }
        }
        Ok(None)
    }
}

/// Moves the issue and answers the state it is in then; absent when it did not get to one of the stage. Jira lists no
/// transition into the status an issue already has, so without one the issue's status is read back before saying that
/// nothing moved.
async fn advance(
    api: &Api<'_>,
    issue: &str,
    destination: &Destination,
    before: Option<&dyn BeforeTransition>,
) -> Result<Nullable<String>> {
    let path = format!("{issue}/transitions");
    let listed = api.read(&path).await?;
    let Some(transition) = destination.transition(&objects(listed.member("transitions"))?)? else {
        let read = api.read(&format!("{issue}?fields=status")).await?;
        let status = child(child(&read, "fields")?, "status")?;
        let state = status.member("name");
        let is_there = state.as_js().is_some() && destination.is(status)?;
        return Ok(if is_there { Nullable::Value(text(state)?) } else { Nullable::Absent });
    };
    let state = child(transition, "to")?.string("name").map(|name| name.well_formed().into_owned());
    let id = text(transition.member("id"))?;
    let sending = before
        .zip(state.as_deref())
        .map(|(before, state)| move |ctx: Ctx| async move { before.sending(&ctx, state).await });
    let options = Options {
        method: Method::POST,
        body: Some(obj! { "transition" => obj! { "id" => id } }.into()),
        authority: sending.as_ref().map(|sending| sending as &dyn Authority),
        ..Options::default()
    };
    api.request(&path, options).await?;
    Ok(Nullable::or_null(state))
}

#[async_trait]
impl TicketWriter for Jira {
    /// Confirmed when the credential may add comments in the project.
    async fn ticket_access(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
    ) -> Result<TicketAccess> {
        let path = format!(
            "/rest/api/3/mypermissions?projectKey={}&permissions=ADD_COMMENTS,TRANSITION_ISSUES",
            encode_uri_component(project(connection)?)
        );
        let answer = self.api(ctx, connection, credential).read(&path).await?;
        let comments = child(child(&answer, "permissions")?, "ADD_COMMENTS")?;
        if comments.bool("havePermission") == Some(true) {
            return Ok(TicketAccess { state: EventConnectionWriteAccessState::Confirmed, reason: None });
        }
        let reason = "이슈에 코멘트를 쓸 권한이 없습니다.".to_owned();
        Ok(TicketAccess { state: EventConnectionWriteAccessState::Denied, reason: Some(reason) })
    }

    /// Keeps the one Milo comment on the issue, found again by its marker among the credential's own comments when its id
    /// is lost, and for a stage takes the workflow transition into the status the factory definition names, or else into
    /// one of the stage's status category. A passed review moves the issue only to a named status.
    async fn ticket_write(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketWrite,
        before: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        let issue = issue_path(&input.object_id)?;
        let api = self.api(ctx, connection, credential);
        let comment = Comment { api: &api, issue: &issue, input };
        let comment_id = upsert(&comment, input.comment_id.as_deref()).await?;
        let unmoved = TicketWriteOutcome { comment_id, ..TicketWriteOutcome::default() };
        let Some(stage) = input.stage else { return Ok(unmoved) };
        let named = named_state(&input.states, stage).map(to_lower_case);
        if stage == TicketStatusRecordStage::TicketReviewed && named.is_none() {
            return Ok(unmoved);
        }
        let state = advance(&api, &issue, &Destination { stage, named }, before).await?;
        Ok(TicketWriteOutcome { transitioned: !state.is_absent(), state, ..unmoved })
    }
}
