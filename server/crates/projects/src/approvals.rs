//! The rules approved decisions are used by: an approval binds every prerequisite revision, those of other requests
//! included, and a changed prerequisite ends the approval of what rests on it.

use std::sync::Arc;
use std::vec::IntoIter;

use async_trait::async_trait;
use base::Result;
use cstore::{
    Decision, DecisionStatus, Evolution, EvolutionStatus, EvolutionTargetKind, FrozenDecision, Project, Run,
    WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, Failure, ensure};
use indexmap::IndexMap;
use js::locale_compare;
use jsjson::{Object, Value};
use platform::{Context, hash};
use records::{Entry, listed, put, required};
use requests::{
    Approvals, assert_decision_scope, cancellation_requested, decision_adoptions_ready, decision_coverage_complete,
};

/// Why a run stopped that worked on a decision which changed.
const DECISION_CHANGED: &str = "승인한 결정 또는 선행 결정이 변경되었습니다.";

/// What a decision's approval stands for, in the order its fingerprint has.
const APPROVED_MEMBERS: [&str; 9] = [
    "body",
    "verification",
    "prerequisites",
    "scope",
    "originalRequest",
    "requiredScenarios",
    "owningContracts",
    "adoptionPrerequisites",
    "basis",
];

/// The approval rules over the stored decisions.
pub struct DecisionApprovals {
    context: Arc<Context>,
}

/// Frozen decisions by id: one that comes again keeps its place and takes the latest value.
type Frozen = IndexMap<String, FrozenDecision>;

/// An approved decision while its prerequisites are frozen.
struct Freezing {
    decision: Entry<Decision>,
    /// The prerequisites that are not frozen yet.
    left: IntoIter<String>,
    /// The prerequisites that are, with everything they rest on.
    frozen: Frozen,
}

impl Freezing {
    /// Adds the decision to what it rests on. It must be approved with exactly the prerequisites it now has.
    fn finish(mut self) -> Result<Frozen> {
        sort(&mut self.frozen);
        let is_as_approved = self.frozen.values().eq(&self.decision.value.approved_prerequisites);
        ensure(is_as_approved, Code::NotReady)?;
        let digest = fingerprint(self.decision.object());
        let Decision { id, revision, .. } = self.decision.value;
        self.frozen.insert(id.clone(), FrozenDecision { digest, id, revision });
        Ok(self.frozen)
    }
}

fn sort(frozen: &mut Frozen) {
    frozen.sort_by(|a, _, b, _| locale_compare(a, b));
}

/// The fingerprint of what a decision's approval stands for, each member as stored.
fn fingerprint(decision: &Object) -> String {
    let approved = APPROVED_MEMBERS.into_iter().map(|key| (key, decision.member(key)));
    hash(approved.collect::<Object>())
}

impl DecisionApprovals {
    pub fn new(context: Arc<Context>) -> DecisionApprovals {
        DecisionApprovals { context }
    }

    /// Refuses (`conflict`) a run whose decisions, approved as they are now, are no longer the revisions it froze.
    pub async fn assert_frozen_decisions(&self, ctx: &Ctx, run: &Run) -> Result<()> {
        let current = self.approved_decisions(ctx, &run.project_id, &run.decision_ids, true).await?;
        ensure(current == run.decision_revisions, Code::Conflict)
    }

    /// Freezes the decision and everything it rests on, depth first.
    async fn freeze(&self, ctx: &Ctx, project_id: &str, id: &str, require_adoptions: bool) -> Result<Frozen> {
        // From the decision to the prerequisite being frozen, each resting on the next.
        let mut path = vec![self.approved(ctx, project_id, id, require_adoptions).await?];
        loop {
            let next = path.last_mut().and_then(|freezing| freezing.left.next());
            if let Some(id) = next {
                let is_on_path = path.iter().any(|freezing| freezing.decision.value.id == id);
                ensure(!is_on_path, Code::InvalidInput)?;
                path.push(self.approved(ctx, project_id, &id, require_adoptions).await?);
                continue;
            }
            let frozen = path.pop().map(Freezing::finish).transpose()?.unwrap_or_default();
            match path.last_mut() {
                Some(consumer) => consumer.frozen.extend(frozen),
                None => return Ok(frozen),
            }
        }
    }

    /// The decision, of the project (`not_found`), approved and with everything that approval needs besides its
    /// prerequisites.
    async fn approved(&self, ctx: &Ctx, project_id: &str, id: &str, require_adoptions: bool) -> Result<Freezing> {
        let store = &*self.context.store;
        let decision = required::<Decision>(ctx, store, id).await?;
        ensure(decision.value.project_id == project_id, Code::NotFound)?;
        ensure(decision.value.status == DecisionStatus::Approved, Code::NotReady)?;
        if require_adoptions {
            ensure(!self.is_evolving(ctx, project_id, id).await?, Code::NotReady)?;
        }
        let project = required::<Project>(ctx, store, project_id).await?.value;
        assert_decision_scope(ctx, &self.context, &project, &decision).await?;
        if require_adoptions {
            ensure(decision_adoptions_ready(ctx, store, &project, &decision.value).await?, Code::NotReady)?;
        }
        Ok(Freezing { left: decision.value.prerequisites.clone().into_iter(), decision, frozen: Frozen::new() })
    }

    /// Whether a proposed evolution targets the decision.
    async fn is_evolving(&self, ctx: &Ctx, project_id: &str, id: &str) -> Result<bool> {
        let evolutions = listed::<Evolution>(ctx, &*self.context.store, Some(project_id)).await?;
        Ok(evolutions.iter().any(|evolution| {
            evolution.value.status == EvolutionStatus::Proposed
                && evolution
                    .value
                    .targets
                    .iter()
                    .any(|target| target.kind == EvolutionTargetKind::Decision && target.id == id)
        }))
    }

    async fn covers_approved(&self, ctx: &Ctx, request: &Entry<WorkRequest>) -> Result<bool> {
        let WorkRequest { project_id, decision_ids, .. } = &request.value;
        self.approved_decisions(ctx, project_id, decision_ids, true).await?;
        let mut decisions = Vec::with_capacity(decision_ids.len());
        for id in decision_ids {
            decisions.push(required::<Decision>(ctx, &*self.context.store, id).await?.value);
        }
        decision_coverage_complete(request.object(), &decisions.iter().collect::<Vec<_>>())
    }

    /// Takes the approval from an approved decision whose prerequisite changed.
    async fn propose_again(&self, ctx: &Ctx, decision: &Entry<Decision>) -> Result<()> {
        if decision.value.status != DecisionStatus::Approved {
            return Ok(());
        }
        let proposed = decision
            .object()
            .clone()
            .with("status", DecisionStatus::Proposed.as_str())
            .with("approvedBy", Value::Null)
            .with("approvedPrerequisites", Value::Array(Vec::new()))
            .with("updatedAt", self.context.now());
        put::<Decision>(ctx, &*self.context.store, proposed, decision.value.revision).await?;
        Ok(())
    }

    /// Sends the request back to decision; a cancelled one stays cancelled.
    async fn await_decision(&self, ctx: &Ctx, request_id: &str) -> Result<()> {
        let store = &*self.context.store;
        let request = required::<WorkRequest>(ctx, store, request_id).await?;
        if matches!(request.value.state, WorkRequestState::NeedsDecision | WorkRequestState::Cancelled) {
            return Ok(());
        }
        let state = WorkRequestState::NeedsDecision.as_str();
        let waiting = request.object().clone().with("state", state).with("updatedAt", self.context.now());
        put::<WorkRequest>(ctx, store, waiting, request.value.revision).await?;
        Ok(())
    }

    /// Asks every run of the decisions but the producing one to stop.
    async fn stop_runs(
        &self,
        ctx: &Ctx,
        project_id: &str,
        changed: &[String],
        producing_run_id: Option<&str>,
    ) -> Result<()> {
        let store = &*self.context.store;
        for run in listed::<Run>(ctx, store, Some(project_id)).await? {
            let frozen = run.value.decision_revisions.iter().map(|frozen| &frozen.id);
            let uses_changed = run.value.decision_ids.iter().chain(frozen).any(|id| changed.contains(id));
            if uses_changed && producing_run_id != Some(&*run.value.id) {
                let stopping = cancellation_requested(&run, self.context.now()).with("reason", DECISION_CHANGED);
                put::<Run>(ctx, store, stopping, run.value.revision).await?;
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Approvals for DecisionApprovals {
    /// Each decision must be the project's (`not_found`) and approved, with its scope still standing, and approved with
    /// exactly the frozen prerequisites it now has (`not_ready`); a prerequisite cycle is `invalid_input`. With
    /// `require_adoptions`, one that a proposed evolution targets or whose adoptions are not in effect is `not_ready` too.
    async fn approved_decisions(
        &self,
        ctx: &Ctx,
        project_id: &str,
        ids: &[String],
        require_adoptions: bool,
    ) -> Result<Vec<FrozenDecision>> {
        let mut frozen = Frozen::new();
        for id in ids {
            frozen.extend(self.freeze(ctx, project_id, id, require_adoptions).await?);
        }
        sort(&mut frozen);
        Ok(frozen.into_values().collect())
    }

    async fn assert_acyclic_decision(
        &self,
        ctx: &Ctx,
        project_id: &str,
        id: &str,
        prerequisites: &[String],
    ) -> Result<()> {
        // From the decision to the prerequisite looked at, each with those of its own that are left to look at.
        let mut path = vec![(id.to_owned(), Vec::from(prerequisites).into_iter())];
        while let Some((_, left)) = path.last_mut() {
            let Some(id) = left.next() else {
                path.pop();
                continue;
            };
            ensure(path.iter().all(|(on_path, _)| *on_path != id), Code::InvalidInput)?;
            let decision = required::<Decision>(ctx, &*self.context.store, &id).await?.value;
            ensure(decision.project_id == project_id, Code::NotFound)?;
            path.push((id, decision.prerequisites.into_iter()));
        }
        Ok(())
    }

    /// The decisions that rest on the changed one are proposed again, without an approver and approved prerequisites; its
    /// request and theirs wait for a decision again unless they are cancelled.
    async fn invalidate_dependents(
        &self,
        ctx: &Ctx,
        project_id: &str,
        id: &str,
        producing_run_id: Option<&str>,
    ) -> Result<()> {
        let store = &*self.context.store;
        let changed = with_dependents(id, &listed::<Decision>(ctx, store, Some(project_id)).await?);
        for changed_id in &changed {
            let decision = required::<Decision>(ctx, store, changed_id).await?;
            if changed_id != id {
                self.propose_again(ctx, &decision).await?;
            }
            self.await_decision(ctx, &decision.value.request_id).await?;
        }
        self.stop_runs(ctx, project_id, &changed, producing_run_id).await
    }

    /// An unchanged decision that is still authorized stays usable after its request is analysed again. A public failure
    /// of a check answers false; any other one is a failure.
    async fn request_decisions_ready(&self, ctx: &Ctx, request: &Entry<WorkRequest>) -> Result<bool> {
        if request.value.decision_ids.is_empty() {
            return Ok(false);
        }
        match self.covers_approved(ctx, request).await {
            Err(error) if error.find::<Failure>().is_some() => Ok(false),
            covered => covered,
        }
    }
}

/// The decision's id and those of the decisions that rest on it, through others too.
fn with_dependents(id: &str, decisions: &[Entry<Decision>]) -> Vec<String> {
    let mut found = vec![id.to_owned()];
    let mut next = 0;
    while let Some(prerequisite) = found.get(next).cloned() {
        for Decision { id, prerequisites, .. } in decisions.iter().map(|decision| &decision.value) {
            if prerequisites.contains(&prerequisite) && !found.contains(id) {
                found.push(id.clone());
            }
        }
        next += 1;
    }
    found
}
