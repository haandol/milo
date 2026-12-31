//! The projects feature's approval rules as the recorded services had them.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use base::Result;
use cstore::{
    Decision, DecisionStatus, Evolution, EvolutionStatus, EvolutionTargetKind, FrozenDecision, Project, Run,
    WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, Failure, ensure};
use jsjson::{Object, Value, obj};
use platform::{Context, hash};
use records::{Entry, listed, put, required};
use requests::{
    Approvals, assert_decision_scope, cancellation_requested, decision_adoptions_ready, decision_coverage_complete,
};

pub struct StoredApprovals {
    pub context: Arc<Context>,
}

/// The fingerprint of a decision's reviewed content.
fn digest(decision: &Object) -> String {
    let reviewed = [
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
    hash(reviewed.into_iter().map(|key| (key, decision.member(key))).collect::<Object>())
}

fn frozen_objects(frozen: impl IntoIterator<Item = FrozenDecision>) -> Value {
    let object = |frozen: FrozenDecision| {
        obj! { "id" => frozen.id, "revision" => frozen.revision, "digest" => frozen.digest }
    };
    frozen.into_iter().map(object).collect()
}

type Frozen = BTreeMap<String, FrozenDecision>;

impl StoredApprovals {
    /// Freezes the decision and everything it rests on into `frozen`, and answers those.
    async fn freeze(
        &self,
        ctx: &Ctx,
        project: &Project,
        id: &str,
        requires_adoptions: bool,
        stack: &[String],
    ) -> Result<Frozen> {
        let store = &*self.context.store;
        ensure(!stack.iter().any(|visited| visited == id), Code::InvalidInput)?;
        let decision = required::<Decision>(ctx, store, id).await?;
        ensure(decision.value.project_id == project.id, Code::NotFound)?;
        ensure(decision.value.status == DecisionStatus::Approved, Code::NotReady)?;
        if requires_adoptions {
            let evolutions: Vec<Entry<Evolution>> = listed(ctx, store, Some(&project.id)).await?;
            let is_evolving = evolutions.iter().any(|evolution| {
                evolution.value.status == EvolutionStatus::Proposed
                    && evolution
                        .value
                        .targets
                        .iter()
                        .any(|target| target.kind == EvolutionTargetKind::Decision && target.id == id)
            });
            ensure(!is_evolving, Code::NotReady)?;
        }
        assert_decision_scope(ctx, &self.context, project, &decision).await?;
        if requires_adoptions {
            ensure(decision_adoptions_ready(ctx, store, project, &decision.value).await?, Code::NotReady)?;
        }
        let stack = [stack, &[id.to_owned()]].concat();
        let mut frozen = Frozen::new();
        for prerequisite in &decision.value.prerequisites {
            frozen.extend(Box::pin(self.freeze(ctx, project, prerequisite, requires_adoptions, &stack)).await?);
        }
        let recorded = decision.object().array("approvedPrerequisites").unwrap_or_default();
        ensure(frozen_objects(frozen.values().cloned()) == Value::from(recorded), Code::NotReady)?;
        let Decision { id, revision, .. } = decision.value.clone();
        frozen.insert(id.clone(), FrozenDecision { digest: digest(decision.object()), id, revision });
        Ok(frozen)
    }

    async fn assert_acyclic(&self, ctx: &Ctx, project_id: &str, id: &str, stack: &[String]) -> Result<()> {
        ensure(!stack.iter().any(|visited| visited == id), Code::InvalidInput)?;
        let decision = required::<Decision>(ctx, &*self.context.store, id).await?.value;
        ensure(decision.project_id == project_id, Code::NotFound)?;
        let stack = [stack, &[id.to_owned()]].concat();
        for prerequisite in &decision.prerequisites {
            Box::pin(self.assert_acyclic(ctx, project_id, prerequisite, &stack)).await?;
        }
        Ok(())
    }

    async fn covers_approved(&self, ctx: &Ctx, request: &Entry<WorkRequest>) -> Result<bool> {
        let WorkRequest { project_id, decision_ids, .. } = &request.value;
        self.approved_decisions(ctx, project_id, decision_ids, true).await?;
        let mut decisions = Vec::new();
        for id in decision_ids {
            decisions.push(required::<Decision>(ctx, &*self.context.store, id).await?.value);
        }
        decision_coverage_complete(request.object(), &decisions.iter().collect::<Vec<_>>())
    }
}

#[async_trait]
impl Approvals for StoredApprovals {
    async fn approved_decisions(
        &self,
        ctx: &Ctx,
        project_id: &str,
        ids: &[String],
        require_adoptions: bool,
    ) -> Result<Vec<FrozenDecision>> {
        let mut frozen = Frozen::new();
        for id in ids {
            let project = required::<Project>(ctx, &*self.context.store, project_id).await?.value;
            frozen.extend(self.freeze(ctx, &project, id, require_adoptions, &[]).await?);
        }
        Ok(frozen.into_values().collect())
    }

    async fn assert_acyclic_decision(
        &self,
        ctx: &Ctx,
        project_id: &str,
        id: &str,
        prerequisites: &[String],
    ) -> Result<()> {
        for prerequisite in prerequisites {
            self.assert_acyclic(ctx, project_id, prerequisite, &[id.to_owned()]).await?;
        }
        Ok(())
    }

    async fn invalidate_dependents(&self, ctx: &Ctx, project_id: &str, id: &str, _: Option<&str>) -> Result<()> {
        let (store, now) = (&*self.context.store, self.context.now());
        let decisions: Vec<Entry<Decision>> = listed(ctx, store, Some(project_id)).await?;
        let mut affected = vec![id.to_owned()];
        while let Some(next) = decisions.iter().map(|decision| &decision.value).find(|decision| {
            !affected.contains(&decision.id) && decision.prerequisites.iter().any(|id| affected.contains(id))
        }) {
            affected.push(next.id.clone());
        }
        for affected_id in &affected {
            let decision = required::<Decision>(ctx, store, affected_id).await?;
            if affected_id != id && decision.value.status == DecisionStatus::Approved {
                let record = decision
                    .object()
                    .clone()
                    .with("status", "proposed")
                    .with("approvedBy", Value::Null)
                    .with("approvedPrerequisites", Value::Array(Vec::new()))
                    .with("updatedAt", now);
                put::<Decision>(ctx, store, record, decision.value.revision).await?;
            }
            let request = required::<WorkRequest>(ctx, store, &decision.value.request_id).await?;
            if !matches!(request.value.state, WorkRequestState::NeedsDecision | WorkRequestState::Cancelled) {
                let record = request.object().clone().with("state", "needs_decision").with("updatedAt", now);
                put::<WorkRequest>(ctx, store, record, request.value.revision).await?;
            }
        }
        let affected: HashSet<&String> = affected.iter().collect();
        let runs: Vec<Entry<Run>> = listed(ctx, store, Some(project_id)).await?;
        for run in &runs {
            let frozen = run.value.decision_revisions.iter().map(|frozen| &frozen.id);
            if run.value.decision_ids.iter().chain(frozen).any(|id| affected.contains(id)) {
                let reason = "승인한 결정 또는 선행 결정이 변경되었습니다.";
                let record = cancellation_requested(run, now).with("reason", reason);
                put::<Run>(ctx, store, record, run.value.revision).await?;
            }
        }
        Ok(())
    }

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
