//! Whether a decision still states what its request's analysis makes of its scope.

use base::Result;
use cstore::{Baseline, BaselineStatus, Decision, DecisionScope, DecisionScopeOwnerMode, Project, WorkRequest};
use ctx::Ctx;
use domain::{Code, ensure};
use jsjson::Object;
use platform::{ACTIVE_SOURCE_PROVIDERS, Context};
use records::{Entry, required, stored};

use crate::adoptions::assert_adoption_unchanged;
use crate::contract::{decision_contract, preserve_decision_criteria};
use crate::decision_basis::decision_work_scope;
use crate::order::same_selection;

/// Checks a decision's canonical metadata again, as review and every consumer of a frozen approval do, historical
/// records included, in this order:
///
/// 1. the decision and its request belong to the project (`not_found`);
/// 2. it has a scope and adoption prerequisites, and its original request, required scenarios, owning contracts and
///    body are exactly what its scope makes of the request's current analysis (`not_ready`; a body whose appended
///    contract was edited is `invalid_input`);
/// 3. its basis is the request's current basis (`conflict`);
/// 4. each referenced business model or profile belongs to the project (`not_found`) and still has the reviewed content
///    at the referenced revision, or the next one when that adopted it (`conflict`);
/// 5. the project's provider takes work and its adopted baseline is the one the request was analysed on (`not_ready`).
pub async fn assert_decision_scope(
    ctx: &Ctx,
    context: &Context,
    project: &Project,
    decision: &Entry<Decision>,
) -> Result<()> {
    let store = &*context.store;
    let request = required::<WorkRequest>(ctx, store, &decision.value.request_id).await?;
    let is_theirs = request.value.project_id == project.id && decision.value.project_id == project.id;
    ensure(is_theirs, Code::NotFound)?;
    let (Some(_), Some(adoptions)) = (&decision.value.scope, &decision.value.adoption_prerequisites) else {
        return domain::fail(Code::NotReady);
    };
    assert_stated_contract(request.object(), decision)?;
    let basis = context.basis(ctx, project, Some(request.object())).await?;
    ensure(decision.value.basis == basis, Code::Conflict)?;
    for prerequisite in adoptions {
        assert_adoption_unchanged(ctx, store, &project.id, prerequisite).await?;
    }
    ensure(is_analysed_on_baseline(ctx, context, project, &request.value).await?, Code::NotReady)
}

/// Refuses a decision that does not record exactly what its scope makes of the request's analysis.
fn assert_stated_contract(request: &Object, decision: &Entry<Decision>) -> Result<()> {
    let contract = decision_contract(request, decision.object().member("scope"))?;
    let recorded = contract.recorded();
    let is_recorded = |key: &str| same_selection(decision.object().member(key), recorded.member(key));
    let is_stated = ["originalRequest", "requiredScenarios", "owningContracts"].into_iter().all(is_recorded);
    ensure(is_stated, Code::NotReady)?;
    let body = preserve_decision_criteria(&decision.value.body, &contract)?;
    ensure(body == decision.value.body, Code::NotReady)
}

async fn is_analysed_on_baseline(
    ctx: &Ctx,
    context: &Context,
    project: &Project,
    request: &WorkRequest,
) -> Result<bool> {
    let Some(baseline_id) = &project.baseline_id else { return Ok(false) };
    let baseline = stored::<Baseline>(ctx, &*context.store, baseline_id).await?.map(|baseline| baseline.value);
    let (Some(baseline), Some(analysis)) = (baseline, &request.analysis) else { return Ok(false) };
    Ok(ACTIVE_SOURCE_PROVIDERS.contains(&project.connection.provider)
        && baseline.project_id == project.id
        && baseline.status == BaselineStatus::Adopted
        && analysis.baseline_id == baseline.id
        && baseline.adopted_sha.as_ref() == Some(&analysis.source_sha))
}

/// Whether the decisions cover every analysed context, rule, handoff and scenario of the request as stored and every
/// analysed owner, as their scope's owner or the document it branches from. A request whose analysed scope cannot be
/// resolved is `not_ready`.
pub fn decision_coverage_complete(request: &Object, decisions: &[&Decision]) -> Result<bool> {
    let work = decision_work_scope(request)?;
    let scopes: Vec<&DecisionScope> = decisions.iter().filter_map(|decision| decision.scope.as_ref()).collect();
    let covers =
        |id: &String, of: fn(&DecisionScope) -> &Vec<String>| scopes.iter().any(|scope| of(scope).contains(id));
    let owns = |path: &String| {
        scopes.iter().map(|scope| &scope.owner).any(|owner| {
            owner.path == *path
                || (owner.mode == DecisionScopeOwnerMode::Branch && owner.branch_of.as_ref() == Some(path))
        })
    };
    Ok(work.contexts.iter().all(|context| covers(&context.id, |scope| &scope.context_ids))
        && work.rules.iter().all(|rule| covers(&rule.id, |scope| &scope.rule_ids))
        && work.handoffs.iter().all(|handoff| covers(&handoff.id, |scope| &scope.handoff_ids))
        && work.scenarios.iter().all(|scenario| covers(&scenario.id, |scope| &scope.scenario_ids))
        && work.work_units.iter().flat_map(|unit| &unit.realizations).all(|contract| owns(&contract.path)))
}
