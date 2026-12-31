//! The ticket review's section and label on an issue.

use async_trait::async_trait;
use base::Result;
use connectors::values::{WrongShape, child, objects, text};
use cstore::EventConnection;
use ctx::Ctx;
use domain::{Code, normalize_name};
use events::{Credential, LabelChange, TicketReviewOutcome, TicketReviewWrite, TicketReviewer, Unchanged};
use js::strict_equal;
use jsjson::{JsStr, Object, obj};
use workscope::ticket::{REVIEW_LABEL, with_section};

use super::{Graphql, Linear, confirmed};
use crate::tracker::posted_id;

const ISSUE: &str = "query MiloReviewIssue($id: String!) { issue(id: $id) { id title description team { id } labels(first: 100) { nodes { id name } } } }";
const LABELS: &str = "query MiloReviewLabels($name: String!) { issueLabels(filter: {name: {eqIgnoreCase: $name}}, first: 50) { nodes { id name isGroup team { id } } } }";
const LABEL_CREATE: &str = "mutation MiloReviewLabelCreate($name: String!, $team: String!) { issueLabelCreate(input: {name: $name, teamId: $team}) { success issueLabel { id } } }";
const MARKS: &str = "mutation MiloReviewMarks($id: String!, $input: IssueUpdateInput!) { issueUpdate(id: $id, input: $input) { success } }";

fn is_review_label(label: &Object) -> bool {
    label.string("name").is_some_and(|name| normalize_name(&name.well_formed()) == REVIEW_LABEL)
}

/// Whether an issue of the team can carry the label: it is the workspace's or the team's own, and no group of labels.
fn is_usable(label: &Object, team: &Object) -> Result<bool, WrongShape> {
    let owner = child(label, "team")?.member("id");
    Ok(label.bool("isGroup") != Some(true) && (owner.is_undefined() || strict_equal(owner, team.member("id"))))
}

impl Graphql<'_> {
    /// The id of the ticket review label for an issue of the team, created for the team when there is none.
    async fn review_label(&self, team: &Object) -> Result<String> {
        let team_id = text(team.member("id"))?;
        let data = self.query(LABELS, obj! { "name" => REVIEW_LABEL }).await?;
        for label in objects(child(&data, "issueLabels")?.member("nodes"))? {
            // An answer with a label that cannot be read does not say there is none to use, so nothing is created on it.
            if is_usable(label, team)? && is_review_label(label) {
                return Ok(text(label.member("id"))?);
            }
        }
        let data = self.mutate(LABEL_CREATE, obj! { "name" => REVIEW_LABEL, "team" => team_id }).await?;
        posted_id(confirmed(&data, "issueLabelCreate")?.member("issueLabel").member("id"))
    }
}

#[async_trait]
impl TicketReviewer for Linear {
    /// Reads the issue and, while it still holds the reviewed content, keeps Milo's ticket review section at the end of
    /// its description and puts the ticket review label on or takes it off, in one update. Adding uses the workspace's or
    /// the team's label of that name, whatever its case, and creates one for the team only when there is none; Milo never
    /// changes or deletes a label itself. A description or label that already is as wanted is not written again.
    async fn ticket_review(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        let graphql = self.graphql(ctx, connection, credential);
        let data = graphql.query(ISSUE, obj! { "id" => &input.object_id }).await?;
        let issue = child(&data, "issue")?;
        let id = issue.string("id").ok_or(Code::NotReady)?;
        let description = issue.string("description").unwrap_or(JsStr::new(""));
        if !unchanged(&issue.text("title"), &description.well_formed()) {
            return Ok(TicketReviewOutcome::Skipped);
        }

        let mut update = Object::new();
        if let Some(section) = &input.section {
            let next = with_section(description, section);
            if next != *description {
                update.set("description", next);
            }
        }
        let mut carried = objects(child(issue, "labels")?.member("nodes"))?;
        carried.retain(|label| is_review_label(label));
        match input.label {
            Some(LabelChange::Add) if carried.is_empty() => {
                update.set("addedLabelIds", [graphql.review_label(child(issue, "team")?).await?]);
            }
            Some(LabelChange::Remove) if !carried.is_empty() => {
                let ids: Vec<String> =
                    carried.iter().map(|label| text(label.member("id"))).collect::<Result<_, _>>()?;
                update.set("removedLabelIds", ids);
            }
            _ => {}
        }
        if !update.is_empty() {
            let data = graphql.mutate(MARKS, obj! { "id" => id, "input" => update }).await?;
            confirmed(&data, "issueUpdate")?;
        }
        Ok(TicketReviewOutcome::Written)
    }
}
