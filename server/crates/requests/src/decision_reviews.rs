//! Reviewing decisions: a person's approval of one or several, or their return with an opinion.

use std::collections::HashMap;

use base::Result;
use cstore::{
    Baseline, BaselineStatus, Decision, DecisionOpinionAction, DecisionStatus, FrozenDecision, Role, WorkRequest,
    WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::{Object, Value, obj};
use platform::Context;
use records::{Entry, put, required, stored};

use crate::decision_scope::assert_decision_scope;
use crate::input::{positive_integer, strict_object, text};
use crate::order::dependency_order;
use crate::requests::Requests;

/// The most decisions of one review.
const MAX_BUNDLE: usize = 50;

/// The longest opinion a returned decision carries, in code points.
const MAX_OPINION: usize = 4000;

/// What a review decides for every decision it names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Verdict {
    Approval,
    Return { action: DecisionOpinionAction, opinion: String },
}

impl Verdict {
    /// The verdict of a review's `action` and `opinion`: a return states an opinion of 1 to [`MAX_OPINION`] code points
    /// that is not blank, and an approval states none.
    fn read(input: &Object) -> Result<Verdict> {
        let action = input.string("action").and_then(|action| action.to_str()).ok_or(Code::InvalidInput)?;
        if action == "approve" {
            ensure(!input.has("opinion"), Code::InvalidInput)?;
            return Ok(Verdict::Approval);
        }
        let action = DecisionOpinionAction::parse(action).ok_or(Code::InvalidInput)?;
        let opinion = text(input.string("opinion"), 1, MAX_OPINION)?.well_formed().trim().to_owned();
        ensure(!opinion.is_empty(), Code::InvalidInput)?;
        Ok(Verdict::Return { action, opinion })
    }

    fn status(&self) -> DecisionStatus {
        match self {
            Verdict::Approval => DecisionStatus::Approved,
            Verdict::Return { action: DecisionOpinionAction::Reject, .. } => DecisionStatus::Rejected,
            Verdict::Return { action: DecisionOpinionAction::RequestChanges, .. } => {
                DecisionStatus::ChangesRequested
            }
        }
    }
}

/// One decision revision of a review.
#[derive(Clone, Debug, PartialEq)]
struct Reviewed {
    id: String,
    revision: f64,
}

impl Reviewed {
    fn read(input: &Value) -> Result<Reviewed> {
        let input = strict_object(input, &["id", "revision"])?;
        let id = text(input.string("id"), 1, usize::MAX)?.well_formed().into_owned();
        Ok(Reviewed { id, revision: positive_integer(input, "revision")? })
    }
}

/// One person's review of a bundle of decisions.
struct Review<'a> {
    context: &'a Context,
    requests: &'a Requests,
    actor_id: &'a str,
    project_id: &'a str,
    verdict: &'a Verdict,
}

impl Requests {
    /// Reviews one decision revision, `{ revision, action, opinion }`, as [`review_decisions`](Self::review_decisions)
    /// does a bundle of it alone.
    pub async fn review_decision(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        input: &Value,
    ) -> Result<Entry<Decision>> {
        let input = strict_object(input, &["revision", "action", "opinion"])?;
        let reviewed = Reviewed { id: id.to_owned(), revision: positive_integer(input, "revision")? };
        let verdict = Verdict::read(input)?;
        let reviewed = self.review(ctx, actor_id, project_id, &[reviewed], &verdict).await?;
        Ok(reviewed.into_iter().next().ok_or(Code::InternalError)?)
    }

    /// Reviews a bundle of 1 to 50 decision revisions, each named once, with one action:
    /// `{ decisions: [{ id, revision }], action, opinion }`. The action approves, requests changes or rejects. A return
    /// states an opinion for the whole bundle, which each returned decision keeps with the project's secrets redacted
    /// and from which Milo redrafts it (see [`pending_redraft`](crate::pending_redraft)); an approval states none.
    ///
    /// The actor needs contributor access, and every decision belongs to the project (`not_found`). An approval needs
    /// the project's adopted baseline to be the source's current version (`not_ready`). In one transaction, recorded as
    /// the actor's `decisions.reviewed`, each member must be a decision whose request the actor owns, at the reviewed
    /// revision and on the request's current basis (`conflict`); an approval also needs a request that is not cancelled
    /// (`cancelled`) and a valid decision scope (see [`assert_decision_scope`]).
    ///
    /// Approval then records the members in prerequisite order, a return in the reverse order, a cycle among them being
    /// `invalid_input`, so the bundle commits only after every member's authority and basis pass. The answer is in the
    /// bundle's order.
    pub async fn review_decisions(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        input: &Value,
    ) -> Result<Vec<Entry<Decision>>> {
        let input = strict_object(input, &["decisions", "action", "opinion"])?;
        let verdict = Verdict::read(input)?;
        let bundle = input.array("decisions").filter(|bundle| (1..=MAX_BUNDLE).contains(&bundle.len()));
        let bundle = bundle.ok_or(Code::InvalidInput)?.iter().map(Reviewed::read).collect::<Result<Vec<_>>>()?;
        self.review(ctx, actor_id, project_id, &bundle, &verdict).await
    }

    async fn review(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        bundle: &[Reviewed],
        verdict: &Verdict,
    ) -> Result<Vec<Entry<Decision>>> {
        let context = &*self.context;
        context.project(ctx, actor_id, project_id, Role::Contributor).await?;
        let ids: Vec<&str> = bundle.iter().map(|reviewed| reviewed.id.as_str()).collect();
        let revisions: HashMap<&str, f64> =
            bundle.iter().map(|reviewed| (reviewed.id.as_str(), reviewed.revision)).collect();
        ensure(revisions.len() == ids.len(), Code::InvalidInput)?;
        for id in &ids {
            let decision = required::<Decision>(ctx, &*context.store, id).await?;
            ensure(decision.value.project_id == project_id, Code::NotFound)?;
        }
        if *verdict == Verdict::Approval {
            assert_current_baseline(ctx, context, actor_id, project_id).await?;
        }
        let review = &Review { context, requests: self, actor_id, project_id, verdict };
        let target = ids.join(",");
        let (ids, revisions) = (&ids, &revisions);
        let recorded = context.write(ctx, actor_id, project_id, "decisions.reviewed", &target, |ctx| async move {
            let mut prerequisites = HashMap::new();
            for Reviewed { id, revision } in bundle {
                let (decision, _) = review.reviewable(&ctx, id, *revision).await?;
                prerequisites.insert(id.as_str(), decision.value.prerequisites);
            }
            let prerequisites = prerequisites.iter().map(|(id, list)| (*id, list.as_slice())).collect();
            let mut ordered = dependency_order(ids.iter().copied(), &prerequisites).ok_or(Code::InvalidInput)?;
            if *verdict != Verdict::Approval {
                ordered.reverse();
            }
            let mut recorded = HashMap::new();
            for id in ordered {
                let revision = revisions.get(id).copied().ok_or(Code::InternalError)?;
                recorded.insert(id, review.record(&ctx, id, revision).await?);
            }
            Ok(ids.iter().filter_map(|id| recorded.remove(id)).collect())
        });
        recorded.await
    }

    /// Makes the request ready once its decisions are (a cancelled request stays cancelled) and needs_decision
    /// otherwise: decision review can finish while model or profile adoption waits, and every execution prerequisite
    /// still gates readiness.
    async fn refresh_decision_readiness(&self, ctx: &Ctx, request_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let current = required::<WorkRequest>(ctx, store, request_id).await?;
        let is_ready = self.approvals.request_decisions_ready(ctx, &current).await?;
        let state = match current.value.state {
            WorkRequestState::Cancelled => WorkRequestState::Cancelled,
            _ if is_ready => WorkRequestState::Ready,
            _ => WorkRequestState::NeedsDecision,
        };
        if state != current.value.state {
            let now = self.context.now();
            let record = current.object().clone().with("state", state.as_str()).with("updatedAt", now);
            put::<WorkRequest>(ctx, store, record, current.value.revision).await?;
        }
        Ok(())
    }
}

/// Refuses an approval while the project's adopted baseline is not the source's current version.
async fn assert_current_baseline(ctx: &Ctx, context: &Context, actor_id: &str, project_id: &str) -> Result<()> {
    let source = context.current_source(ctx, actor_id, project_id).await?;
    let project = context.project(ctx, actor_id, project_id, Role::Viewer).await?;
    let baseline = match &project.baseline_id {
        Some(id) => stored::<Baseline>(ctx, &*context.store, id).await?,
        None => None,
    };
    let is_current = baseline.is_some_and(|baseline| {
        baseline.value.status == BaselineStatus::Adopted
            && baseline.value.adopted_sha.as_ref() == Some(&source.branch_sha)
    });
    ensure(is_current, Code::NotReady)
}

impl Review<'_> {
    /// The decision and its request as stored now, while the actor may record this verdict on that revision of it.
    async fn reviewable(
        &self,
        ctx: &Ctx,
        id: &str,
        revision: f64,
    ) -> Result<(Entry<Decision>, Entry<WorkRequest>)> {
        let context = self.context;
        let decision = required::<Decision>(ctx, &*context.store, id).await?;
        ensure(decision.value.project_id == self.project_id, Code::NotFound)?;
        let request = required::<WorkRequest>(ctx, &*context.store, &decision.value.request_id).await?;
        let project = context.own_request(ctx, self.actor_id, &request.value).await?;
        let basis = context.basis(ctx, &project, Some(request.object())).await?;
        ensure(decision.value.revision == revision && decision.value.basis == basis, Code::Conflict)?;
        if *self.verdict == Verdict::Approval {
            ensure(request.value.state != WorkRequestState::Cancelled, Code::Cancelled)?;
            assert_decision_scope(ctx, context, &project, &decision).await?;
        }
        Ok((decision, request))
    }

    /// Records the verdict on the decision, checked again because an earlier member's record may have changed it.
    async fn record(&self, ctx: &Ctx, id: &str, revision: f64) -> Result<Entry<Decision>> {
        let Review { context, requests, actor_id, project_id, verdict } = *self;
        let (decision, request) = self.reviewable(ctx, id, revision).await?;
        let (approved_by, prerequisites) = match verdict {
            Verdict::Approval => {
                let approvals = &requests.approvals;
                let prerequisites = &decision.value.prerequisites;
                let frozen = approvals.approved_decisions(ctx, project_id, prerequisites, false).await?;
                if decision.value.status == DecisionStatus::Approved {
                    approvals.approved_decisions(ctx, project_id, &[id.to_owned()], false).await?;
                    requests.refresh_decision_readiness(ctx, &request.value.id).await?;
                    return Ok(decision);
                }
                (Some(actor_id), frozen)
            }
            Verdict::Return { .. } => (None, Vec::new()),
        };
        let mut record = decision
            .object()
            .clone()
            .with("status", verdict.status().as_str())
            .with("approvedBy", Value::or_null(approved_by))
            .with("approvedPrerequisites", prerequisites.iter().map(frozen_object).collect::<Value>())
            .with("updatedAt", context.now());
        if let Verdict::Return { action, opinion } = verdict {
            let opinion = obj! {
                "action" => action.as_str(),
                "body" => context.store.redact(ctx, project_id, opinion).await?,
                "actorId" => actor_id,
                "at" => context.now(),
                "revision" => revision,
            };
            record.set("opinion", opinion);
        }
        let recorded = put(ctx, &*context.store, record, revision).await?;
        requests.refresh_decision_readiness(ctx, &request.value.id).await?;
        if *verdict != Verdict::Approval {
            requests.approvals.invalidate_dependents(ctx, project_id, id, None).await?;
        }
        context.store.audit(ctx, project_id, actor_id, "decision.reviewed", id, context.now())?;
        Ok(recorded)
    }
}

/// A frozen decision revision as a decision records it.
fn frozen_object(frozen: &FrozenDecision) -> Object {
    obj! { "id" => &frozen.id, "revision" => frozen.revision, "digest" => &frozen.digest }
}
