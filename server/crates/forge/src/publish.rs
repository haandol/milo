//! A candidate as a pull request, and the end of one.

use base::Result;
use connectors::source::{Authority, PublishInput, is_digits};
use connectors::values::{child, object, text};
use cstore::{RemotePull, RemotePullState};
use domain::{Code, ensure};
use git::Repository;
use http::Method;
use js::encode_uri_component;
use jsjson::{Object, obj};

use crate::api::{Api, encoded_segments};

impl Api<'_> {
    /// Pushes the candidate onto its Milo branch and creates or updates its pull request.
    ///
    /// The repository, the base, the pull request and its head are checked first, and one that is not the expected one is
    /// refused before anything is sent. An update goes only to the pull request Milo recorded, read by its id whatever
    /// others a person opened from the branch, and only while it is open at the expected head; a first pull request goes
    /// only onto a branch that shows none. Fetching and building the tree send nothing; the authority is checked right
    /// before the push and before each write of the pull request. From the first write of the pull request on, whatever
    /// does not end in the pull request reading back with the pushed head and the draft state is `outcome_unknown`: an
    /// answer that does not name the created pull request, a conversion that did not happen, a read that failed.
    pub async fn publish(
        &self,
        git: &Repository,
        input: &PublishInput,
        authority: &dyn Authority,
    ) -> Result<RemotePull> {
        let probe = self.probe().await?;
        let is_same_repository = probe.repository_id == self.connection.repository_id;
        ensure(is_same_repository && probe.capabilities.publish != Some(false), Code::ProviderDenied)?;
        ensure(probe.branch_sha == input.base_sha, Code::Conflict)?;
        let existing = match &input.expected_pull {
            Some(id) => Some(self.pull(id).await?),
            None => self.find_pull(&input.branch).await?,
        };
        let is_expected = match &existing {
            Some(pull) => {
                pull.state == RemotePullState::Open
                    && pull.branch == input.branch
                    && Some(&pull.head_sha) == input.expected_head.as_ref()
            }
            None => input.expected_head.is_none(),
        };
        ensure(is_expected, Code::Conflict)?;

        let head = git.publish(self.ctx, self.connection, self.credential, input, authority).await?;

        let collection = if self.is_github() { "pulls" } else { "merge_requests" };
        let collection = format!("{}/{collection}", self.repository());
        let body = self.pull_body(input);
        authority.check(self.ctx).await?;
        let id = match existing {
            Some(pull) => {
                let method = if self.is_github() { Method::PATCH } else { Method::PUT };
                let path = format!("{collection}/{}", pull.remote_id);
                self.write(method, &path, Some(body), authority).await?;
                // GitLab reads the draft state from the title; GitHub changes it only through GraphQL.
                if self.is_github() && pull.draft != input.draft {
                    self.set_draft(&path, &head, input.draft, authority).await.map_err(|_| Code::OutcomeUnknown)?;
                }
                pull.remote_id
            }
            None => {
                let created = self.write(Method::POST, &collection, Some(body), authority).await?;
                Some(self.number(&created)).filter(|id| is_digits(id)).ok_or(Code::OutcomeUnknown)?
            }
        };
        let published = self.pull(&id).await.map_err(|_| Code::OutcomeUnknown)?;
        ensure(published.head_sha == head && published.draft == input.draft, Code::OutcomeUnknown)?;
        Ok(published)
    }

    /// What a pull request of the input is created with or updated to.
    fn pull_body(&self, input: &PublishInput) -> Object {
        let target = &self.connection.branch;
        if self.is_github() {
            return obj! {
                "title" => &input.title,
                "body" => &input.body,
                "head" => &input.branch,
                "base" => target,
                "draft" => input.draft,
            };
        }
        let title = if input.draft { format!("Draft: {}", input.title) } else { input.title.clone() };
        obj! {
            "title" => title,
            "description" => &input.body,
            "source_branch" => &input.branch,
            "target_branch" => target,
        }
    }

    /// Converts the GitHub pull request at `path` to a draft or marks it ready, while its head is still the one that was
    /// just pushed.
    async fn set_draft(&self, path: &str, head: &str, draft: bool, authority: &dyn Authority) -> Result<()> {
        let pull = self.read(path).await?.ok_or(Code::Conflict)?;
        let current = text(child(&pull, "head")?.member("sha"))?;
        ensure(current == head, Code::Conflict)?;
        authority.check(self.ctx).await?;
        let id = text(pull.member("node_id"))?;
        let mutation = if draft { "convertPullRequestToDraft" } else { "markPullRequestReadyForReview" };
        let query = format!(
            "mutation MiloDraft($id: ID!) {{ {mutation}(input: {{pullRequestId: $id}}) {{ pullRequest {{ id isDraft }} }} }}"
        );
        let body = obj! { "query" => query, "variables" => obj! { "id" => id } };
        let answer = self.write(Method::POST, "/graphql", Some(body), authority).await?;
        // GraphQL answers a mutation it refused with a success that lists errors.
        ensure(answer.truthy() && !object(&answer)?.truthy("errors"), Code::OutcomeUnknown)
    }

    /// Closes the pull request without merging it, then deletes its source branch while that still points at the pull
    /// request's head. A closed one stays closed, a merged one is refused with `conflict` before anything is sent, and a
    /// branch that moved or is gone is left as it is. Answers whether the branch is gone.
    pub async fn close_pull(&self, pull: &RemotePull, authority: &dyn Authority) -> Result<bool> {
        let current = self.pull(&pull.remote_id).await?;
        ensure(current.state != RemotePullState::Merged, Code::Conflict)?;
        let (repository, id) = (self.repository(), &pull.remote_id);
        if current.state == RemotePullState::Open {
            let (method, path, body) = if self.is_github() {
                (Method::PATCH, format!("{repository}/pulls/{id}"), obj! { "state" => "closed" })
            } else {
                (Method::PUT, format!("{repository}/merge_requests/{id}"), obj! { "state_event" => "close" })
            };
            self.write(method, &path, Some(body), authority).await?;
        }
        let Some(head) = self.read_branch(&current.branch).await? else { return Ok(true) };
        if head != pull.head_sha {
            return Ok(false);
        }
        let path = if self.is_github() {
            format!("{repository}/git/refs/heads/{}", encoded_segments(&current.branch))
        } else {
            format!("{repository}/repository/branches/{}", encode_uri_component(&current.branch))
        };
        self.write(Method::DELETE, &path, None, authority).await?;
        Ok(true)
    }
}
