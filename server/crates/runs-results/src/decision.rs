use base::Result;
use cstore::{
    Baseline, BaselineStatus, Decision, DecisionScopeOwner, DecisionScopeOwnerMode, DecisionStatus, Project, Run,
    WorkRequest, WorkRequestState,
};
use ctx::Ctx;
use domain::{Code, ensure};
use indexmap::IndexMap;
use js::strict_equal;
use jsjson::{JsStr, Object, Value, obj};
use platform::{Context, ensure_active, hash};
use records::{Entry, listed, put, required, stored, unique};
use requests::{
    AdoptionReference, Approvals, Contract, adoption_prerequisite_object, assert_preserved_decision_criteria,
    decision_adoptions, decision_contract, preserve_decision_criteria, redrafts,
};

use crate::results::Answer;
use crate::values::{items, or_null, read_list, text};

/// Records a decision run's answer as a proposed decision of its request and answers its id. The writes are the caller's
/// transaction's.
///
/// The run's actor must still own the request's work on an active project. The request must be the project's and not
/// cancelled (`not_ready`), and the run's basis, adopted baseline and source version must still be those of the request's
/// analysis, with the run not stopped (`conflict`).
///
/// The decision's scope becomes its contract (see [`decision_contract`]): one decision per owner path of the request, which
/// keeps every criterion it recorded; a new owner or branch owns no path of the baseline; owners that ask the same question
/// at the same boundary are one path or one's branch. Prerequisites are distinct decisions of the project that form no
/// cycle, and adoption references are fingerprinted, earlier ones kept.
///
/// A decision whose members stay the same is kept as it is. A changed one is proposed again, which invalidates its
/// dependents, and the request waits for a decision. A redraft is recorded on the returned decision it was admitted for,
/// which keeps the opinion it was returned with and is proposed again even when nothing else changed; a decision that was
/// approved, revised or returned again since then is not overwritten (`conflict`).
pub(crate) async fn accept_decision(
    ctx: &Ctx,
    context: &Context,
    approvals: &dyn Approvals,
    answer: Answer<'_>,
    project: &Project,
) -> Result<String> {
    let Answer { run, candidate, .. } = answer;
    let store = &*context.store;
    let request_id = run.value.request_id.as_deref().filter(|id| !id.is_empty()).ok_or(Code::NotReady)?;
    let request = required::<WorkRequest>(ctx, store, request_id).await?;
    let actor = context.user(ctx, &run.value.actor_id).await?;
    context.own_request(ctx, &actor.id, &request.value).await?;
    ensure_active(project)?;
    let baseline = current_baseline(ctx, context, run, project, &request).await?;

    let contract = decision_contract(request.object(), candidate.member("scope"))?;
    let known = KnownDecisions::of(listed::<Decision>(ctx, store, Some(&project.id)).await?, &run.value);
    let earlier = known.earlier(&run.value, &request.value, &contract)?;
    let owner = &contract.scope.owner;
    if matches!(owner.mode, DecisionScopeOwnerMode::New | DecisionScopeOwnerMode::Branch) {
        let is_of_baseline = baseline.value.coverage.iter().any(|file| file.path == owner.path);
        ensure(!is_of_baseline, Code::Conflict)?;
    }
    let mut others = known.owning.iter().filter_map(|decision| decision.value.scope.as_ref());
    ensure(others.all(|scope| may_coexist(owner, &scope.owner)), Code::Conflict)?;

    let prerequisites: Vec<String> = items(candidate.member("prerequisites")).iter().map(text).collect();
    ensure(unique(prerequisites.iter().cloned()).len() == prerequisites.len(), Code::InvalidInput)?;
    let id = match earlier {
        Some(earlier) => earlier.value.id.clone(),
        None => context.new_entity(&project.id)?.id,
    };
    approvals.assert_acyclic_decision(ctx, &project.id, &id, &prerequisites).await?;
    for prerequisite in &prerequisites {
        let prerequisite = required::<Decision>(ctx, store, prerequisite).await?;
        ensure(prerequisite.value.project_id == project.id, Code::InvalidInput)?;
    }
    let adoptions = adoption_prerequisites(ctx, context, project, earlier, candidate).await?;

    let mut proposed = obj! {
        "requestId" => &request.value.id,
        "title" => candidate.member("title"),
        "body" => preserve_decision_criteria(candidate.string("body").unwrap_or(JsStr::new("")), &contract)?,
        "verification" => candidate.member("verification"),
        "prerequisites" => prerequisites,
        "basis" => &run.value.basis,
    };
    proposed.extend(contract.recorded());
    proposed.set("adoptionPrerequisites", adoptions);
    if let Some(earlier) = earlier
        && known.returned.is_none()
        && states(earlier.object(), &proposed)
    {
        return Ok(id);
    }

    let (mut record, expected) = match earlier {
        Some(earlier) => (earlier.object().clone(), earlier.value.revision),
        None => (context.entity(&project.id, &id).object(), 0.0),
    };
    record.extend(proposed);
    let record = record
        .with("status", DecisionStatus::Proposed.as_str())
        .with("approvedBy", Value::Null)
        .with("approvedPrerequisites", Value::Array(vec![]))
        .with("updatedAt", context.now());
    put::<Decision>(ctx, store, record, expected).await?;
    if earlier.is_some() {
        approvals.invalidate_dependents(ctx, &project.id, &id, Some(&run.value.id)).await?;
    }
    wait_for_decision(ctx, context, &request.value.id, &id).await?;
    Ok(id)
}

/// The project's adopted baseline, once the request and the run still rest on it.
async fn current_baseline(
    ctx: &Ctx,
    context: &Context,
    run: &Entry<Run>,
    project: &Project,
    request: &Entry<WorkRequest>,
) -> Result<Entry<Baseline>> {
    let baseline = match project.baseline_id.as_deref() {
        Some(id) if !id.is_empty() => stored::<Baseline>(ctx, &*context.store, id).await?,
        _ => None,
    };
    let is_open = request.value.project_id == project.id && request.value.state != WorkRequestState::Cancelled;
    ensure(is_open, Code::NotReady)?;
    let basis = context.basis(ctx, project, Some(request.object())).await?;
    let analysis = request.object().member("analysis");
    let source_sha = Value::from(&run.value.source_sha);
    let is_current = |baseline: &Entry<Baseline>| {
        let id = Value::from(&baseline.value.id);
        run.value.basis == basis
            && baseline.value.status == BaselineStatus::Adopted
            && strict_equal(run.object().member("baselineId"), &id)
            && strict_equal(baseline.object().member("adoptedSha"), &source_sha)
            && strict_equal(analysis.member("baselineId"), &id)
            && strict_equal(analysis.member("sourceSha"), &source_sha)
            && !run.value.cancel_requested
    };
    Ok(baseline.filter(is_current).ok_or(Code::Conflict)?)
}

/// The project's decisions that own something.
struct KnownDecisions {
    /// The returned decision the run redrafts. Its opinion may ask for another owner, so it never conflicts with its own
    /// redraft.
    returned: Option<Entry<Decision>>,
    owning: Vec<Entry<Decision>>,
}

impl KnownDecisions {
    fn of(decisions: Vec<Entry<Decision>>, run: &Run) -> KnownDecisions {
        let is_redrafted = |decision: &Entry<Decision>| {
            run.redraft.as_ref().is_some_and(|redraft| redraft.decision_id == decision.value.id)
        };
        let (mut returned, mut owning): (Vec<_>, Vec<_>) = decisions.into_iter().partition(is_redrafted);
        owning.retain(|decision| decision.value.scope.is_some());
        KnownDecisions { returned: returned.pop(), owning }
    }

    /// The decision the answer is recorded on: the returned one it redrafts, or the request's own with the same owner; None
    /// for a new decision. `conflict` when the redraft no longer holds or another decision has the owner already.
    fn earlier(&self, run: &Run, request: &WorkRequest, contract: &Contract) -> Result<Option<&Entry<Decision>>> {
        let path = &contract.scope.owner.path;
        let mut of_owner = self.owning.iter().filter(|decision| {
            decision.value.request_id == request.id
                && decision.value.scope.as_ref().is_some_and(|scope| scope.owner.path == *path)
        });
        let earlier = if run.redraft.is_some() {
            let returned = self.returned.as_ref().filter(|returned| redrafts(run, &returned.value));
            Some(returned.filter(|_| of_owner.next().is_none()).ok_or(Code::Conflict)?)
        } else {
            let earlier = of_owner.next();
            ensure(of_owner.next().is_none(), Code::Conflict)?;
            earlier
        };
        if let Some(earlier) = earlier {
            assert_preserved_decision_criteria(earlier, contract)?;
        }
        Ok(earlier)
    }
}

/// Whether a decision with the owner may stand beside one of the project's: they ask different questions, are one path
/// asking the same question, or one is the other's branch.
fn may_coexist(owner: &DecisionScopeOwner, other: &DecisionScopeOwner) -> bool {
    let is_same_question = other.question == owner.question && other.boundary == owner.boundary;
    if other.path == owner.path {
        return is_same_question;
    }
    let is_branch = |owner: &DecisionScopeOwner| owner.mode == DecisionScopeOwnerMode::Branch;
    let is_branch_of = |branch: &DecisionScopeOwner, path: &str| branch.branch_of.as_deref() == Some(path);
    let has_rationale = owner.rationale.as_deref().is_some_and(|rationale| !rationale.is_empty());
    let branches_off = is_branch(owner)
        && has_rationale
        && (is_branch_of(owner, &other.path) || (is_branch(other) && owner.branch_of == other.branch_of));
    !is_same_question || branches_off || (is_branch(other) && is_branch_of(other, &owner.path))
}

/// The decision's adoption prerequisites: the ones it had, then those of the candidate, fingerprinted now. A reference it
/// had keeps its place.
async fn adoption_prerequisites(
    ctx: &Ctx,
    context: &Context,
    project: &Project,
    earlier: Option<&Entry<Decision>>,
    candidate: &Object,
) -> Result<Value> {
    let recorded = earlier.map_or(&Value::Undefined, |earlier| earlier.object().member("adoptionPrerequisites"));
    let key = |reference: &Value| (text(reference.member("kind")), text(reference.member("id")));
    let mut adoptions: IndexMap<(String, String), Value> =
        items(recorded).iter().map(|reference| (key(reference), reference.clone())).collect();
    let references: Vec<AdoptionReference> = read_list(candidate.member("adoptionPrerequisites"))?;
    for adoption in decision_adoptions(ctx, &*context.store, &project.id, &references).await? {
        let adoption = Value::from(adoption_prerequisite_object(&adoption));
        adoptions.insert(key(&adoption), adoption);
    }
    Ok(adoptions.into_values().collect())
}

/// Whether the record states every one of the members already.
fn states(record: &Object, members: &Object) -> bool {
    members.iter().all(|(key, value)| hash(value) == hash(or_null(record.member(key))))
}

/// Has the request wait for the approval of the decision, which becomes one of its own.
async fn wait_for_decision(ctx: &Ctx, context: &Context, request_id: &str, decision_id: &str) -> Result<()> {
    let request = required::<WorkRequest>(ctx, &*context.store, request_id).await?;
    let decisions = request.value.decision_ids.iter().cloned().chain([decision_id.to_owned()]);
    let waiting = request
        .object()
        .clone()
        .with("decisionIds", unique(decisions))
        .with("state", WorkRequestState::NeedsDecision.as_str())
        .with("updatedAt", context.now());
    put::<WorkRequest>(ctx, &*context.store, waiting, request.value.revision).await.map(drop)
}
