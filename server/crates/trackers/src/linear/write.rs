//! Milo's comment on an issue and the workflow states of its stages.

use async_trait::async_trait;
use base::Result;
use connectors::values::{child, js_number, objects, text};
use cstore::{EventConnection, EventConnectionWriteAccessState, Nullable, TicketStatusRecordStage};
use ctx::Ctx;
use domain::{Code, code_of};
use events::{BeforeTransition, Credential, TicketAccess, TicketWrite, TicketWriteOutcome, TicketWriter};
use js::{strict_equal, to_lower_case};
use jsjson::{Object, obj};

use super::{Graphql, Linear, confirmed};
use crate::tracker::{MarkedComment, named_state, names_review, posted_id, upsert};

const TEAM: &str = "query MiloTeam($team: String!) { teams(filter: {key: {eq: $team}}) { nodes { id } } }";
const ISSUE: &str = "query MiloIssue($id: String!) { issue(id: $id) { id team { states { nodes { id name type position } } } comments(first: 100) { nodes { id body user { id } } } } }";
const VIEWER: &str = "query MiloViewer { viewer { id } }";
const COMMENT_UPDATE: &str = "mutation MiloCommentUpdate($id: String!, $body: String!) { commentUpdate(id: $id, input: {body: $body}) { success } }";
const COMMENT_CREATE: &str = "mutation MiloCommentCreate($issue: String!, $body: String!) { commentCreate(input: {issueId: $issue, body: $body}) { success comment { id } } }";
const ISSUE_STATE: &str = "mutation MiloIssueState($id: String!, $state: String!) { issueUpdate(id: $id, input: {stateId: $state}) { success } }";

struct Comment<'a> {
    graphql: &'a Graphql<'a>,
    /// The issue with its comments.
    issue: &'a Object,
    input: &'a TicketWrite,
}

#[async_trait]
impl MarkedComment for Comment<'_> {
    async fn find(&self) -> Result<Option<String>> {
        let data = self.graphql.query(VIEWER, Object::new()).await?;
        let viewer = child(&data, "viewer")?;
        for comment in objects(child(self.issue, "comments")?.member("nodes"))? {
            let is_own = strict_equal(child(comment, "user")?.member("id"), viewer.member("id"));
            if is_own && comment.string("body").is_some_and(|body| body.contains(&self.input.marker)) {
                return Ok(Some(text(comment.member("id"))?));
            }
        }
        Ok(None)
    }

    async fn update(&self, id: &str) -> Result<bool> {
        let variables = obj! { "id" => id, "body" => &self.input.body };
        let answer = self.graphql.mutate(COMMENT_UPDATE, variables).await;
        match answer.and_then(|data| confirmed(&data, "commentUpdate").map(drop)) {
            Ok(()) => Ok(true),
            // A GraphQL error on the update, as for a deleted comment: the comment counts as gone.
            Err(error) if code_of(&error) == Code::Conflict => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn create(&self) -> Result<String> {
        let variables = obj! { "issue" => &self.input.object_id, "body" => &self.input.body };
        let data = self.graphql.mutate(COMMENT_CREATE, variables).await?;
        posted_id(confirmed(&data, "commentCreate")?.member("comment").member("id"))
    }
}

/// The state of a team a stage moves an issue to: the one the factory definition names, or else the first one, in the
/// team's order, that is completed for done, started and named for review for review, and started for started.
fn stage_state<'a>(
    mut states: Vec<&'a Object>,
    stage: TicketStatusRecordStage,
    named: Option<&str>,
) -> Option<&'a Object> {
    // A position that is no number leaves the two it is compared with where they are.
    js::stable_sort(&mut states, |a, b| js_number(a.member("position")) < js_number(b.member("position")));
    let named = named.map(to_lower_case);
    let is_kind = |state: &Object, kind: &str| state.string("type").is_some_and(|it| *it == kind);
    states.into_iter().find(|state| {
        let name = js::string(state.member("name"));
        let name = name.well_formed();
        match (&named, stage) {
            (Some(named), _) => to_lower_case(&name) == *named,
            (None, TicketStatusRecordStage::Done) => is_kind(state, "completed"),
            (None, TicketStatusRecordStage::Review) => is_kind(state, "started") && names_review(&name),
            (None, _) => is_kind(state, "started"),
        }
    })
}

#[async_trait]
impl TicketWriter for Linear {
    /// Confirmed when the credential sees the connection's team. Linear has no query that answers what an API key or OAuth
    /// token may do, so this proves read access to the team only: a write Linear then refuses for the credential is
    /// `provider_denied`.
    async fn ticket_access(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
    ) -> Result<TicketAccess> {
        let graphql = self.graphql(ctx, connection, credential);
        let data = graphql.query(TEAM, obj! { "team" => &connection.scope }).await?;
        if objects(child(&data, "teams")?.member("nodes"))?.is_empty() {
            let reason = "팀에 접근할 수 없습니다.".to_owned();
            return Ok(TicketAccess { state: EventConnectionWriteAccessState::Denied, reason: Some(reason) });
        }
        Ok(TicketAccess { state: EventConnectionWriteAccessState::Confirmed, reason: None })
    }

    /// Keeps the one Milo comment and for a stage moves the issue to its state. A passed review moves the issue only to a
    /// state the factory definition names.
    async fn ticket_write(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketWrite,
        before: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        let graphql = self.graphql(ctx, connection, credential);
        let data = graphql.query(ISSUE, obj! { "id" => &input.object_id }).await?;
        let issue = child(&data, "issue")?;
        let comment = Comment { graphql: &graphql, issue, input };
        let comment_id = upsert(&comment, input.comment_id.as_deref()).await?;
        let unmoved = TicketWriteOutcome { comment_id, ..TicketWriteOutcome::default() };
        let Some(stage) = input.stage else { return Ok(unmoved) };
        let named = named_state(&input.states, stage);
        if stage == TicketStatusRecordStage::TicketReviewed && named.is_none() {
            return Ok(unmoved);
        }

        let states = objects(child(child(issue, "team")?, "states")?.member("nodes"))?;
        let Some(target) = stage_state(states, stage, named) else { return Ok(unmoved) };
        let state = target.string("name").map(|name| name.well_formed().into_owned());
        if let Some((before, state)) = before.zip(state.as_deref()) {
            before.sending(ctx, state).await?;
        }
        let variables = obj! { "id" => &input.object_id, "state" => text(target.member("id"))? };
        let data = graphql.mutate(ISSUE_STATE, variables).await?;
        confirmed(&data, "issueUpdate")?;
        Ok(TicketWriteOutcome { transitioned: true, state: Nullable::or_null(state), ..unmoved })
    }
}
