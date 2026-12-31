//! What a person may do with an improvement batch now.

use base::Result;
use cstore::{Pull, RemotePullState, Role, Run};
use ctx::Ctx;
use domain::{Code, code_of};
use factory_loop_domain::{improvement_of, leavable_out};
use jsjson::{Object, obj};
use loop_records::owned;
use platform::ensure_active;

use crate::Improvements;

/// What an actor may do with a batch now, as the server decides each request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImprovementActions {
    /// Whether [`Improvements::end`] would accept it.
    pub end: bool,
    /// Whether [`Improvements::recompare`] without points would start a comparison.
    pub recompare: bool,
    /// The points a redo of the batch's open pull request may leave out; empty when no redo is possible.
    pub leave_out: Vec<String>,
}

impl ImprovementActions {
    /// The actions as the API answers them.
    pub fn object(&self) -> Object {
        obj! {
            "end" => self.end,
            "recompare" => self.recompare,
            "leaveOut" => self.leave_out.as_slice(),
        }
    }
}

impl Improvements {
    /// What the actor may do with the batch now, for a management screen to offer exactly those controls. A member who is
    /// not an administrator may do none of it.
    ///
    /// It changes nothing but what a provider read records, and after a provider read that fails it answers that no
    /// comparison would start. While the store cannot be read it fails, because what it would answer is unknown.
    pub async fn actions(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        run_id: &str,
    ) -> Result<ImprovementActions> {
        let context = &*self.context;
        let project = context.project(ctx, actor_id, project_id, Role::Viewer).await?;
        let run = &owned::<Run>(ctx, &*context.store, project_id, run_id).await?.value;
        let improvement = improvement_of(run).ok_or(Code::NotFound)?;
        if context.role(ctx, actor_id, project_id).await? != Role::Admin {
            return Ok(ImprovementActions::default());
        }
        let end = improvement.ended.is_none() && unless_refused(self.endable(ctx, run).await)?.is_some();
        let bundle = match ensure_active(&project) {
            Ok(()) => self.waiting_bundle(ctx, run).await?,
            Err(_) => None,
        };
        let pull = self.pull_of(ctx, run).await?;
        let mut actions = ImprovementActions { end, ..ImprovementActions::default() };
        let Some(pull) = pull.filter(|_| bundle.is_some()) else { return Ok(actions) };
        match pull.remote.state {
            // One point at least stays.
            RemotePullState::Open => {
                actions.leave_out = Some(leavable_out(run)).filter(|points| points.len() > 1).unwrap_or_default();
            }
            RemotePullState::Merged => {
                actions.recompare = self.is_recomparable(ctx, actor_id, run, &pull).await?;
            }
            RemotePullState::Closed => {}
        }
        Ok(actions)
    }

    /// Whether the merge of the batch's pull request left a definition on the default branch that a comparison can be made
    /// from and that the batch did not compare yet.
    async fn is_recomparable(&self, ctx: &Ctx, actor_id: &str, run: &Run, pull: &Pull) -> Result<bool> {
        let Ok(held) = self.held_definition(ctx, actor_id, run, pull).await else { return Ok(false) };
        if unless_refused(self.held_candidate(ctx, &held).await)?.is_none() {
            return Ok(false);
        }
        let is_new = self.is_new_definition(ctx, run, held.file.as_ref()).await;
        Ok(unless_refused(is_new)?.unwrap_or(false))
    }
}

/// What was answered; None for a refusal. A failure that is no refusal, such as one of the store, stays one.
fn unless_refused<T>(answer: Result<T>) -> Result<Option<T>> {
    match answer {
        Ok(answer) => Ok(Some(answer)),
        Err(error) if code_of(&error) != Code::InternalError => Ok(None),
        Err(error) => Err(error),
    }
}
