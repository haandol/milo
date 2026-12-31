//! The review of a pull request: who approved it, Milo's approval rule and Milo's comments.

use std::collections::{HashSet, VecDeque};

use aws_sdk_codecommit::types::{ApprovalState, PullRequest};
use base::Result;
use connectors::source::{Authority, ReviewRequest, TierComment};
use cstore::RemotePull;
use ctx::Ctx;
use domain::{ApprovalRule, Code, PullCommit, PullReview, PullReviewState, ReviewStatus, fail};
use reviewtier::TIER_COMMENT_MARKER;

use crate::approval_rules::{Approvers, TIER_RULE, tier_rule};
use crate::calls::{read, write};
use crate::pulls::{first_target, merge_base};
use crate::session::{MAX_PAGES, Session, commit_id};

/// How many human commits are walked back from a head at most. Whose work a longer history is stays unknown, which blocks
/// Milo's merge.
const MAX_COMMITS: usize = 100;

impl Session<'_> {
    /// The approvals of the pull request's current revision, its commits, and Milo's approval rule with whether it was
    /// overridden. CodeCommit names the author of a commit by email only, so no commit has a provider identity.
    pub async fn review_state(&self, ctx: &Ctx, id: &str, milo_heads: &[String]) -> Result<PullReviewState> {
        let pull = self.pull_request(ctx, id).await?.ok_or(Code::NotFound)?;
        let revision = pull.revision_id().filter(|revision| !revision.is_empty()).ok_or(Code::NotFound)?;
        let target = first_target(&pull).filter(|target| self.is_own(target)).ok_or(Code::NotFound)?;
        let head = commit_id(target.source_commit())?;

        let call = self.codecommit.get_pull_request_approval_states().pull_request_id(id).revision_id(revision);
        let states = read(ctx, || call.clone().send()).await?;
        let reviews = states.approvals.unwrap_or_default().into_iter().filter_map(|approval| {
            let approved = approval.approval_state == Some(ApprovalState::Approve);
            Some(PullReview {
                identity: approval.user_arn?,
                state: if approved { ReviewStatus::Approved } else { ReviewStatus::Dismissed },
                sha: Some(head.into()),
                bot: false,
            })
        });
        let reviews = reviews.collect();

        let (commits, every_commit) = self.commits(ctx, head, merge_base(target)?, milo_heads).await?;
        let (rule, readable) = self.own_rule(ctx, id, &pull).await?;
        Ok(PullReviewState {
            head_sha: head.into(),
            reviews,
            commits,
            requested: rule.as_ref().map(|rule| rule.members.clone()).unwrap_or_default(),
            rule,
            complete: every_commit && readable,
        })
    }

    /// The commits reachable from the head along every parent until a head Milo published or the merge base, and whether
    /// these are all of them. A person's merge commit brings in the commits behind its other parents.
    async fn commits(
        &self,
        ctx: &Ctx,
        head: &str,
        base: &str,
        milo_heads: &[String],
    ) -> Result<(Vec<PullCommit>, bool)> {
        let mut passed: HashSet<String> = milo_heads.iter().cloned().collect();
        passed.insert(base.to_owned());
        let mut commits = Vec::new();
        let mut pending = VecDeque::from([head.to_owned()]);
        while let Some(sha) = pending.pop_front() {
            // Whose work stands behind a parent the answer does not name is unknown.
            if sha.is_empty() {
                return Ok((commits, false));
            }
            if !passed.insert(sha.clone()) {
                continue;
            }
            if commits.len() >= MAX_COMMITS {
                return Ok((commits, false));
            }
            let Some(commit) = self.commit(ctx, &sha).await? else { return Ok((commits, false)) };
            let email = commit.author().and_then(|author| author.email()).filter(|email| !email.is_empty());
            pending.extend(commit.parents().iter().cloned());
            commits.push(PullCommit {
                sha,
                author_email: email.map(js::to_lower_case),
                parents: commit.parents,
                ..PullCommit::default()
            });
        }
        Ok((commits, true))
    }

    /// Milo's approval rule, None when the pull request has none, and whether what it has can be read.
    async fn own_rule(&self, ctx: &Ctx, id: &str, pull: &PullRequest) -> Result<(Option<ApprovalRule>, bool)> {
        let content = tier_rule(pull.approval_rules()).and_then(|rule| rule.approval_rule_content());
        let Some(content) = content.filter(|content| !content.is_empty()) else { return Ok((None, true)) };
        let evaluation = self.evaluation(ctx, id, pull).await?;
        let rule = Approvers::parse(content).map(|approvers| ApprovalRule {
            required: approvers.required,
            members: approvers.members,
            overridden: evaluation.is_none_or(|evaluation| evaluation.overridden),
        });
        let readable = rule.is_some();
        Ok((rule, readable))
    }

    /// Makes Milo's approval rule require the approvals from exactly the requested reviewers, and names them in a comment
    /// when the request says so. A rule that requires exactly that already is not written again. Without a required
    /// approval Milo's rule is removed. The repository's other rules are never changed.
    pub async fn request_review(
        &self,
        ctx: &Ctx,
        pull: &RemotePull,
        request: &ReviewRequest,
        authority: &dyn Authority,
    ) -> Result<()> {
        let id = &pull.remote_id;
        let client = &self.codecommit;
        let current = self.pull_at_head(ctx, pull).await?;
        let owned = tier_rule(current.approval_rules());
        if request.required == 0 {
            if owned.is_some() {
                let call =
                    client.delete_pull_request_approval_rule().pull_request_id(id).approval_rule_name(TIER_RULE);
                write(ctx, authority, call.send()).await?;
            }
            return Ok(());
        }
        let members = request.reviewers.iter().map(|reviewer| reviewer.identity.clone()).collect();
        let wanted = Approvers { required: request.required.into(), members };
        match owned {
            None => {
                let call = client
                    .create_pull_request_approval_rule()
                    .pull_request_id(id)
                    .approval_rule_name(TIER_RULE)
                    .approval_rule_content(wanted.to_content());
                write(ctx, authority, call.send()).await?;
            }
            Some(rule) if holds(rule.approval_rule_content(), &wanted) => {}
            Some(_) => {
                let call = client
                    .update_pull_request_approval_rule_content()
                    .pull_request_id(id)
                    .approval_rule_name(TIER_RULE)
                    .new_rule_content(wanted.to_content());
                write(ctx, authority, call.send()).await?;
            }
        }
        if request.announce {
            self.comment(ctx, id, &current, &announcement(request), authority).await?;
        }
        Ok(())
    }

    /// Posts the tier comment on the pull request's current revision, or updates the one Milo posted. The head must still
    /// be the one the tier was judged for.
    pub async fn upsert_tier_comment(
        &self,
        ctx: &Ctx,
        pull: &RemotePull,
        comment: Option<&str>,
        body: &str,
        authority: &dyn Authority,
    ) -> Result<String> {
        let Some(id) = comment.filter(|id| !id.is_empty()) else {
            let current = self.pull_at_head(ctx, pull).await?;
            let posted = self.comment(ctx, &pull.remote_id, &current, body, authority).await?;
            return Ok(posted.ok_or(Code::OutcomeUnknown)?);
        };
        let call = self.codecommit.update_comment().comment_id(id).content(body);
        let answer = write(ctx, authority, call.send()).await?;
        if answer.comment().and_then(|comment| comment.comment_id()) != Some(id) {
            return fail(Code::OutcomeUnknown);
        }
        Ok(id.to_owned())
    }

    /// The tier comment: only one that a session of Milo's own role wrote, never a copy of its marker. A list too long to
    /// read cannot show that there is none.
    pub async fn tier_comment(&self, ctx: &Ctx, id: &str) -> Result<Option<TierComment>> {
        let call =
            self.codecommit.get_comments_for_pull_request().pull_request_id(id).repository_name(self.repository());
        let mut token = None;
        for _ in 0..MAX_PAGES {
            let page = read(ctx, || call.clone().set_next_token(token.clone()).send()).await?;
            for comment in page.comments_for_pull_request_data().iter().flat_map(|thread| thread.comments()) {
                let id = comment.comment_id().filter(|id| !id.is_empty());
                let body = comment.content().filter(|content| content.contains(TIER_COMMENT_MARKER));
                if let (Some(id), Some(body)) = (id, body)
                    && !comment.deleted
                    && self.is_milo(comment.author_arn())
                {
                    return Ok(Some(TierComment { id: id.into(), body: body.into() }));
                }
            }
            token = page.next_token.filter(|token| !token.is_empty());
            if token.is_none() {
                return Ok(None);
            }
        }
        fail(Code::ProviderUnavailable)
    }

    /// The pull request as it is now; refused unless its head is still the one that was read.
    async fn pull_at_head(&self, ctx: &Ctx, pull: &RemotePull) -> Result<PullRequest> {
        let current = self.pull_request(ctx, &pull.remote_id).await?.ok_or(Code::Conflict)?;
        let target = first_target(&current).filter(|target| self.is_own(target));
        if target.and_then(|target| target.source_commit()) != Some(&*pull.head_sha) {
            return fail(Code::Conflict);
        }
        Ok(current)
    }

    /// Comments on the current revision of the pull request; answers the comment's id when CodeCommit states it.
    async fn comment(
        &self,
        ctx: &Ctx,
        id: &str,
        pull: &PullRequest,
        text: &str,
        authority: &dyn Authority,
    ) -> Result<Option<String>> {
        let target = first_target(pull).ok_or(Code::Conflict)?;
        let call = self
            .codecommit
            .post_comment_for_pull_request()
            .pull_request_id(id)
            .repository_name(self.repository())
            .before_commit_id(commit_id(target.destination_commit())?)
            .after_commit_id(commit_id(target.source_commit())?)
            .content(text);
        let answer = write(ctx, authority, call.send()).await?;
        Ok(answer.comment.and_then(|comment| comment.comment_id))
    }
}

/// Whether a rule's content requires what is wanted.
fn holds(content: Option<&str>, wanted: &Approvers) -> bool {
    content.and_then(Approvers::parse).is_some_and(|kept| kept.same(wanted))
}

/// The comment that names the requested reviewers. Characters that would mention someone else or format the text are taken
/// out of their names.
fn announcement(request: &ReviewRequest) -> String {
    let names = request.reviewers.iter().map(|r| r.display_name.replace(['@', '<', '>', '`', '\n', '\r'], " "));
    let names = names.collect::<Vec<_>>().join(", ");
    format!("Milo 리뷰 요청: 필요 승인 {}건 · 요청 대상 {names}", request.required)
}
