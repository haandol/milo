//! Whose authority Milo's own passes over a pull request run under.

use base::Result;
use cstore::{Project, ProjectStatus, Pull, PullMergeState, RemotePullState, Role, Run, User, WorkRequest};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{arr, obj};
use records::{required, unique};
use review_domain::NO_RECONCILER;

use crate::approvals::is_requested_change;
use crate::automation::{Automation, code_of};
use crate::waits::shows;

impl Automation {
    /// The first enabled member who still has contributor access to the project and, for a request's change, authority over
    /// that request's work: the actor of the run that delivered it, then the request's requester, then its assignee;
    /// otherwise an enabled administrator of the project. The installation agent never qualifies.
    ///
    /// When nobody qualifies, an open pull request of an active project shows why Milo stops processing it and the answer is
    /// None; once somebody qualifies again that reason is dropped. An authority that cannot be read fails the call: it passes
    /// the duty to nobody else.
    pub async fn reconciler(&self, ctx: &Ctx, pull: &Pull) -> Result<Option<User>> {
        let user = match self.responsible(ctx, pull).await? {
            Some(user) => Some(user),
            None => self.context.administrator(ctx, &pull.project_id).await?,
        };
        let latest = self.pull(ctx, &pull.id).await?.value;
        let is_shown = shows(&latest.merge_reasons, NO_RECONCILER);
        if user.is_some() && is_shown {
            let mut kept = latest.merge_reasons;
            kept.retain(|reason| reason != NO_RECONCILER);
            let changes = obj! { "mergeState" => PullMergeState::NotRequested.as_str(), "mergeReasons" => kept };
            self.record(ctx, &pull.id, changes).await?;
        } else if user.is_none() && !is_shown && latest.remote.state == RemotePullState::Open {
            let project = required::<Project>(ctx, &*self.context.store, &pull.project_id).await?.value;
            if project.status == ProjectStatus::Active {
                let changes = obj! {
                    "mergeState" => PullMergeState::Blocked.as_str(),
                    "mergeReasons" => arr![NO_RECONCILER],
                };
                self.record(ctx, &pull.id, changes).await?;
            }
        }
        Ok(user)
    }

    /// The first person the change is answerable to who still has authority over it.
    async fn responsible(&self, ctx: &Ctx, pull: &Pull) -> Result<Option<User>> {
        let store = &*self.context.store;
        let run = required::<Run>(ctx, store, &pull.run_id).await?.value;
        let request = match run.request_id.as_deref().filter(|_| is_requested_change(&run)) {
            Some(id) => Some(required::<WorkRequest>(ctx, store, id).await?.value),
            None => None,
        };
        let request = request.as_ref();
        let requester = request.map(|request| request.initiator_id.clone());
        let assignee = request.and_then(|request| request.assignee_id.clone());
        let candidates = unique([Some(run.actor_id), requester, assignee].into_iter().flatten());
        for id in candidates.iter().filter(|id| !id.is_empty()) {
            match self.authorized(ctx, id, pull, request).await {
                Ok(user) => return Ok(Some(user)),
                Err(error) if matches!(code_of(&error), Some(Code::Unauthenticated | Code::Forbidden)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    /// The user, a person who has authority over the pull request's work; `unauthenticated` or `forbidden` for anyone else.
    async fn authorized(&self, ctx: &Ctx, id: &str, pull: &Pull, request: Option<&WorkRequest>) -> Result<User> {
        let user = self.context.user(ctx, id).await?;
        ensure(user.agent != Some(true), Code::Forbidden)?;
        match request {
            Some(request) => self.context.own_request(ctx, id, request).await?,
            None => self.context.project(ctx, id, &pull.project_id, Role::Contributor).await?,
        };
        Ok(user)
    }
}
