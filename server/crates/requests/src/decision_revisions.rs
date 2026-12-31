//! Revising a decision's prose.

use std::collections::HashSet;

use base::Result;
use cstore::{BusinessScenario, Decision, DecisionScope, WorkRequest, WorkRequestState};
use ctx::Ctx;
use domain::{Code, ensure, fail};
use jsjson::{Object, Value, obj};
use platform::Context;
use records::{Entry, put, required};
use store::Redactor;

use crate::adoptions::AdoptionReference;
use crate::contract::{
    Contract, assert_preserved_decision_criteria, decision_contract, keeps_owner, preserve_decision_criteria,
};
use crate::contract_json::scope_object;
use crate::input::{contract_value, contract_values, positive_integer, strict_object, text, texts};
use crate::meaning::reopened;
use crate::requests::Requests;

/// The longest body of a decision, in code points.
const MAX_BODY: usize = 100_000;

/// The longest text of a decision's verification, in code points.
const MAX_VERIFICATION: usize = 4000;

/// The most prerequisites, and adoption prerequisites, of a decision.
const MAX_PREREQUISITES: usize = 50;

/// A revision of a decision as its request's owner states it.
#[derive(Clone, Debug, PartialEq)]
struct Revision {
    /// The decision revision the owner read.
    revision: f64,
    body: String,
    verification: Vec<String>,
    prerequisites: Vec<String>,
    scope: Option<DecisionScope>,
    required_scenarios: Option<Vec<BusinessScenario>>,
    adoptions: Option<Vec<AdoptionReference>>,
}

impl Revision {
    fn read(input: &Value) -> Result<Revision> {
        let input = strict_object(
            input,
            &[
                "revision",
                "body",
                "verification",
                "prerequisites",
                "scope",
                "requiredScenarios",
                "adoptionPrerequisites",
            ],
        )?;
        let revision = Revision {
            revision: positive_integer(input, "revision")?,
            body: text(input.string("body"), 1, MAX_BODY)?.well_formed().into_owned(),
            verification: texts(input.member("verification"), 1, MAX_VERIFICATION)?,
            prerequisites: texts(input.member("prerequisites"), 0, usize::MAX)?,
            scope: input.get("scope").map(|scope| contract_value("decisionScope", scope)).transpose()?,
            required_scenarios: input
                .get("requiredScenarios")
                .map(|scenarios| contract_values("businessScenario", scenarios))
                .transpose()?,
            adoptions: input
                .get("adoptionPrerequisites")
                .map(|adoptions| contract_values("decisionAdoption", adoptions))
                .transpose()?,
        };
        let is_bounded = !revision.verification.is_empty()
            && revision.prerequisites.len() <= MAX_PREREQUISITES
            && revision.adoptions.as_ref().is_none_or(|adoptions| adoptions.len() <= MAX_PREREQUISITES);
        ensure(is_bounded, Code::InvalidInput)?;
        Ok(revision)
    }

    /// The contract the revised scope, or the recorded one, makes of the request's analysis; None for a decision
    /// without a scope. It keeps the recorded owner and criteria. The owner's rationale is the one prose a revised
    /// scope may change; it is kept redacted, as the body is.
    fn contract(
        &self,
        decision: &Entry<Decision>,
        request: &Object,
        redactor: &Redactor,
    ) -> Result<Option<Contract>> {
        let Some(recorded) = &decision.value.scope else {
            let states_scope = self.scope.is_some() || self.required_scenarios.is_some();
            return if states_scope { fail(Code::NotReady) } else { Ok(None) };
        };
        let scope = match &self.scope {
            Some(scope) => {
                let mut scope = scope.clone();
                scope.owner.rationale = scope.owner.rationale.map(|rationale| redactor.redact(&rationale));
                scope_object(&scope).into()
            }
            None => decision.object().member("scope").clone(),
        };
        let contract = decision_contract(request, &scope)?;
        assert_preserved_decision_criteria(decision, &contract)?;
        let keeps_scenarios =
            self.required_scenarios.as_ref().is_none_or(|stated| *stated == contract.required_scenarios);
        ensure(keeps_owner(&recorded.owner, &contract.scope.owner) && keeps_scenarios, Code::InvalidInput)?;
        Ok(Some(contract))
    }

    /// Whether the revision names the adoptions the decision records, or none at all: editing prose does not remove
    /// administrator adoption conditions recorded for the request.
    fn keeps_adoptions(&self, decision: &Decision) -> bool {
        let recorded = decision.adoption_prerequisites.as_deref().unwrap_or_default();
        self.adoptions
            .as_ref()
            .is_none_or(|stated| recorded.iter().map(AdoptionReference::from).eq(stated.iter().cloned()))
    }
}

impl Requests {
    /// Lets a request's owner revise a decision's prose; its business scope and criteria stay those of the request.
    ///
    /// The input names the decision `revision`, the `body` (1 to 100000 code points), the `verification` (at least one
    /// text of 1 to 4000), up to 50 `prerequisites` of the project that form no cycle and do not include the decision,
    /// and optionally the `scope`, the `requiredScenarios` and the `adoptionPrerequisites`, which may not differ from
    /// what the request's analysis and the recorded decision make them (`invalid_input`; `not_ready` for a decision
    /// without a validated scope). The body, the verification and the scope owner's rationale are stored with the
    /// project's secrets redacted.
    ///
    /// A revision that changes nothing answers the decision as it is. Any other leaves the decision proposed again on
    /// the request's current basis, sends the request back to decision and invalidates the decisions that depend on it,
    /// recorded as the actor's `decision.revised`.
    pub async fn revise_decision(
        &self,
        ctx: &Ctx,
        actor_id: &str,
        project_id: &str,
        id: &str,
        input: &Value,
    ) -> Result<Entry<Decision>> {
        let revision = &Revision::read(input)?;
        let (context, approvals) = (&*self.context, &*self.approvals);
        let revised = context.write(ctx, actor_id, project_id, "decision.revised", id, |ctx| async move {
            let ctx = &ctx;
            let store = &*context.store;
            let decision = required::<Decision>(ctx, store, id).await?;
            ensure(decision.value.project_id == project_id, Code::NotFound)?;
            let request = required::<WorkRequest>(ctx, store, &decision.value.request_id).await?;
            let project = context.own_request(ctx, actor_id, &request.value).await?;
            ensure(decision.value.revision == revision.revision, Code::Conflict)?;
            let prerequisites = &revision.prerequisites;
            let distinct: HashSet<&String> = prerequisites.iter().collect();
            let is_repeated = distinct.len() < prerequisites.len();
            ensure(!is_repeated && prerequisites.iter().all(|other| other != id), Code::InvalidInput)?;
            approvals.assert_acyclic_decision(ctx, project_id, id, prerequisites).await?;
            for prerequisite in prerequisites {
                let prerequisite = required::<Decision>(ctx, store, prerequisite).await?;
                ensure(prerequisite.value.project_id == project_id, Code::NotFound)?;
            }
            let redactor = store.redactor(ctx, project_id).await?;
            let contract = revision.contract(&decision, request.object(), &redactor)?;
            ensure(revision.keeps_adoptions(&decision.value), Code::InvalidInput)?;
            let basis = context.basis(ctx, &project, Some(request.object())).await?;
            let changes = changes(revision, &decision, contract.as_ref(), basis, &redactor)?;
            if changes.iter().all(|(key, value)| decision.object().member(key) == value) {
                return Ok(decision);
            }
            let mut record = decision.object().clone();
            record.extend(changes);
            let record = reopened(&record, context.now());
            let revised = put(ctx, store, record, decision.value.revision).await?;
            send_back_to_decision(ctx, context, &request).await?;
            approvals.invalidate_dependents(ctx, project_id, id, None).await?;
            Ok(revised)
        });
        revised.await
    }
}

/// The members of the decision's record the revision states, on the request's current basis.
fn changes(
    revision: &Revision,
    decision: &Entry<Decision>,
    contract: Option<&Contract>,
    basis: String,
    redactor: &Redactor,
) -> Result<Object> {
    let body = redactor.redact(&revision.body);
    let body = match contract {
        Some(contract) => preserve_decision_criteria(&body, contract)?,
        None => body.into(),
    };
    let mut changes = obj! {
        "body" => body,
        "verification" => revision.verification.iter().map(|text| redactor.redact(text)).collect::<Value>(),
        "prerequisites" => revision.prerequisites.as_slice(),
        "basis" => basis,
    };
    if let Some(contract) = contract {
        changes.extend(contract.recorded());
    }
    if let Some(adoptions) = decision.object().get("adoptionPrerequisites").filter(|adoptions| adoptions.truthy()) {
        changes.set("adoptionPrerequisites", adoptions);
    }
    Ok(changes)
}

/// Makes the request of a revised decision wait for its review; a cancelled request stays cancelled.
async fn send_back_to_decision(ctx: &Ctx, context: &Context, request: &Entry<WorkRequest>) -> Result<()> {
    let state = match request.value.state {
        WorkRequestState::Cancelled => WorkRequestState::Cancelled,
        _ => WorkRequestState::NeedsDecision,
    };
    let record = request.object().clone().with("state", state.as_str()).with("updatedAt", context.now());
    put::<WorkRequest>(ctx, &*context.store, record, request.value.revision).await?;
    Ok(())
}
