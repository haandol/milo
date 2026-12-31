//! Milo's writes on an issue: its comment, its progress labels, closing, and the review's section and label.

use std::sync::LazyLock;

use async_trait::async_trait;
use base::Result;
use connectors::providerhttp::Options;
use connectors::source::Authority;
use connectors::values::{item_child, provider_identifier};
use cstore::{EventConnection, EventConnectionWriteAccessState, Nullable, TicketStatusRecordStage};
use ctx::Ctx;
use domain::Code;
use events::{
    BeforeTransition, Credential, LabelChange, TicketAccess, TicketReviewOutcome, TicketReviewWrite,
    TicketReviewer, TicketWrite, TicketWriteOutcome, TicketWriter, Unchanged,
};
use http::Method;
use js::{ascii_pattern, encode_uri_component, strict_equal};
use jsjson::{JsStr, obj};
use regex::Regex;
use workscope::ticket::{REVIEW_LABEL, with_section};

use super::Github;
use crate::api::Api;
use crate::tracker::{MarkedComment, is_number, labels_of, posted_id, upsert};

/// The issue number in a ticket's GitHub URL. A ticket without one cannot be written (`not_ready`).
fn issue_number(url: Option<&str>) -> Result<&str> {
    static PATH: LazyLock<Regex> = LazyLock::new(|| ascii_pattern(r"/issues/(\d+)(?:$|[?#/])"));
    let number = url.and_then(|url| PATH.captures(url)).and_then(|path| path.get(1));
    Ok(number.ok_or(Code::NotReady)?.as_str())
}

/// Takes a label off an issue that may not have it.
async fn remove_label(api: &Api<'_>, issue: &str, label: &str) -> Result<()> {
    let path = format!("{issue}/labels/{}", encode_uri_component(label));
    api.request(&path, Options { method: Method::DELETE, missing: true, ..Options::default() }).await?;
    Ok(())
}

async fn add_label(api: &Api<'_>, issue: &str, label: &str) -> Result<()> {
    api.write(Method::POST, &format!("{issue}/labels"), obj! { "labels" => [label] }).await?;
    Ok(())
}

struct Comment<'a> {
    api: &'a Api<'a>,
    repository: &'a str,
    issue: &'a str,
    input: &'a TicketWrite,
}

#[async_trait]
impl MarkedComment for Comment<'_> {
    fn accepts(&self, id: &str) -> bool {
        is_number(id)
    }

    async fn find(&self) -> Result<Option<String>> {
        let viewer = self.api.read("/user").await?;
        let path = format!("{}/comments", self.issue);
        let origin = &self.api.connection.origin;
        for comment in self.api.http.pages(self.api.ctx, origin, &path, &self.api.headers).await? {
            let is_own = strict_equal(item_child(&comment, "user")?.member("id"), viewer.member("id"));
            let is_marked = comment.member("body").as_js().is_some_and(|body| body.contains(&self.input.marker));
            if is_own && is_marked {
                return provider_identifier(comment.member("id")).map(Some);
            }
        }
        Ok(None)
    }

    async fn update(&self, id: &str) -> Result<bool> {
        let path = format!("{}/issues/comments/{id}", self.repository);
        self.api.update(Method::PATCH, &path, obj! { "body" => &self.input.body }).await
    }

    async fn create(&self) -> Result<String> {
        let path = format!("{}/comments", self.issue);
        let created = self.api.write(Method::POST, &path, obj! { "body" => &self.input.body }).await?;
        posted_id(created.member("id"))
    }
}

#[async_trait]
impl TicketWriter for Github {
    /// Confirmed when the credential may administer, maintain, push to or triage the repository.
    async fn ticket_access(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
    ) -> Result<TicketAccess> {
        let (api, repository) = self.repository(ctx, connection, credential)?;
        let answer = api.read(&repository).await?;
        let refusal = |state, reason: &str| Ok(TicketAccess { state, reason: Some(reason.to_owned()) });
        let Some(permissions) = answer.object("permissions") else {
            return refusal(EventConnectionWriteAccessState::Unknown, "저장소 권한을 확인할 수 없습니다.");
        };
        if ["admin", "maintain", "push", "triage"].iter().any(|key| permissions.bool(*key) == Some(true)) {
            return Ok(TicketAccess { state: EventConnectionWriteAccessState::Confirmed, reason: None });
        }
        refusal(EventConnectionWriteAccessState::Denied, "이슈에 쓸 권한이 없습니다.")
    }

    /// Keeps the one Milo comment on the issue, found again by its marker among the comments of the credential's own
    /// account when its id is lost, and shows the stage: `started` and `review` as one progress label, without the other
    /// one, and `done` by closing the issue as completed. A passed review shows as the ticket review label instead (see
    /// [`TicketReviewer`]), never as a progress label.
    async fn ticket_write(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketWrite,
        before: Option<&dyn BeforeTransition>,
    ) -> Result<TicketWriteOutcome> {
        let (api, repository) = self.repository(ctx, connection, credential)?;
        let issue = format!("{repository}/issues/{}", issue_number(input.url.as_deref())?);
        let comment = Comment { api: &api, repository: &repository, issue: &issue, input };
        let comment_id = upsert(&comment, input.comment_id.as_deref()).await?;

        let started = input.states.started.as_deref().unwrap_or("milo: in progress");
        let in_review = input.states.review.as_deref().unwrap_or("milo: in review");
        let (progress, others): (_, &[&str]) = match input.stage {
            None | Some(TicketStatusRecordStage::TicketReviewed) => {
                return Ok(TicketWriteOutcome { comment_id, ..TicketWriteOutcome::default() });
            }
            Some(TicketStatusRecordStage::Started) => (Some(started), &[in_review]),
            Some(TicketStatusRecordStage::Review) => (Some(in_review), &[started]),
            Some(TicketStatusRecordStage::Done) => (None, &[started, in_review]),
        };
        for label in others {
            remove_label(&api, &issue, label).await?;
        }
        let state = match progress {
            // The issue's own state stays as it was.
            Some(label) => {
                add_label(&api, &issue, label).await?;
                Nullable::Absent
            }
            None => {
                close(&api, &issue, before).await?;
                Nullable::Value("closed".to_owned())
            }
        };
        Ok(TicketWriteOutcome { comment_id, transitioned: true, state })
    }
}

/// Closes an issue as completed.
async fn close(api: &Api<'_>, issue: &str, before: Option<&dyn BeforeTransition>) -> Result<()> {
    let sending = before.map(|before| move |ctx: Ctx| async move { before.sending(&ctx, "closed").await });
    let options = Options {
        method: Method::PATCH,
        body: Some(obj! { "state" => "closed", "state_reason" => "completed" }.into()),
        authority: sending.as_ref().map(|sending| sending as &dyn Authority),
        ..Options::default()
    };
    api.request(issue, options).await?;
    Ok(())
}

#[async_trait]
impl TicketReviewer for Github {
    /// Reads the issue and, while it still holds the reviewed content, keeps Milo's ticket review section at the end of
    /// its body and puts the ticket review label on or takes it off. A body or label that already is as wanted is not
    /// written again. GitHub creates the label the first time it is added to an issue of the repository.
    async fn ticket_review(
        &self,
        ctx: &Ctx,
        connection: &EventConnection,
        credential: &Credential,
        input: &TicketReviewWrite,
        unchanged: &Unchanged<'_>,
    ) -> Result<TicketReviewOutcome> {
        let (api, repository) = self.repository(ctx, connection, credential)?;
        let path = format!("{repository}/issues/{}", issue_number(input.url.as_deref())?);
        let issue = api.read(&path).await?;
        let body = issue.string("body").unwrap_or(JsStr::new(""));
        if !unchanged(&issue.text("title"), &body.well_formed()) {
            return Ok(TicketReviewOutcome::Skipped);
        }
        if let Some(section) = &input.section {
            let next = with_section(body, section);
            if next != *body {
                api.write(Method::PATCH, &path, obj! { "body" => next }).await?;
            }
        }
        let is_labeled = labels_of(issue.member("labels")).iter().any(|label| label == REVIEW_LABEL);
        match input.label {
            Some(LabelChange::Add) if !is_labeled => add_label(&api, &path, REVIEW_LABEL).await?,
            Some(LabelChange::Remove) if is_labeled => remove_label(&api, &path, REVIEW_LABEL).await?,
            _ => {}
        }
        Ok(TicketReviewOutcome::Written)
    }
}
