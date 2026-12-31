//! The business model a profile's workflow references.

use std::collections::HashMap;

use base::Result;
use cruntime::{RuntimeSnapshot, Workflow, WorkflowReferences, WorkflowStep};
use cstore::{
    Baseline, BoundedContext, BusinessModel, BusinessRule, Evidence, Ontology, OntologyStatus, Project,
    SourceVerdict,
};
use ctx::Ctx;
use domain::{Code, ensure};
use platform::Context;
use records::required;
use workscope::scope::{has_accepted_contract_evidence, unresolved_business_contracts, valid_evidence};

/// Checks the business model a workflow references, if any, against the baseline its references name: it is the
/// baseline's adopted model at its revision, without uncertainties; the referenced contexts and rules are resolved,
/// stated or inferred and cited by valid evidence; and each step's rules lie within its contexts and its decision
/// records realize the contracts it works.
pub(crate) async fn ensure_model_references(
    ctx: &Ctx,
    context: &Context,
    project: &Project,
    baseline: &Baseline,
    workflow: &Workflow,
    references: &WorkflowReferences,
    snapshot: &RuntimeSnapshot,
) -> Result<()> {
    let Some(reference) = &references.ontology else { return Ok(()) };
    ensure(project.ontology_enabled, Code::NotReady)?;
    ensure(baseline.ontology_id.as_ref() == Some(&reference.id), Code::Conflict)?;
    let ontology = required::<Ontology>(ctx, &*context.store, &reference.id).await?.value;
    ensure(ontology.project_id == project.id, Code::NotFound)?;
    let is_settled = ontology.status == OntologyStatus::Adopted
        && ontology.adopted_by.is_some()
        && ontology.uncertainties.is_empty();
    ensure(is_settled, Code::NotReady)?;
    let is_referenced = ontology.revision == reference.revision as f64
        && ontology.baseline_id == baseline.id
        && Some(&ontology.source_sha) == baseline.adopted_sha.as_ref();
    ensure(is_referenced, Code::Conflict)?;
    if references.context_ids.is_empty() && references.rule_ids.is_empty() {
        return Ok(());
    }
    let model = ontology.business_model.as_ref().ok_or(Code::NotReady)?;
    let holds = Model::new(model).is_some_and(|model| {
        model.states(references, snapshot) && workflow.steps.iter().all(|step| model.permits(step))
    });
    ensure(holds, Code::NotReady)
}

/// A business model by the ids its references use.
struct Model<'a> {
    model: &'a BusinessModel,
    contexts: HashMap<&'a String, &'a BoundedContext>,
    rules: HashMap<&'a String, &'a BusinessRule>,
}

impl<'a> Model<'a> {
    /// None when the model gives two contexts or two rules one id, so that a reference names no single one.
    fn new(model: &'a BusinessModel) -> Option<Model<'a>> {
        let contexts: HashMap<_, _> = model.contexts.iter().map(|context| (&context.id, context)).collect();
        let rules: HashMap<_, _> = model.rules.iter().map(|rule| (&rule.id, rule)).collect();
        let is_unique = contexts.len() == model.contexts.len() && rules.len() == model.rules.len();
        is_unique.then_some(Model { model, contexts, rules })
    }

    /// Whether the model resolves the referenced contexts, states each of them and each referenced rule of them with
    /// valid evidence, and every such rule is realized by accepted contracts only.
    fn states(&self, references: &WorkflowReferences, snapshot: &RuntimeSnapshot) -> bool {
        let states = |verdict: SourceVerdict, evidence: &[Evidence]| {
            matches!(verdict, SourceVerdict::Stated | SourceVerdict::Inferred) && valid_evidence(evidence, snapshot)
        };
        let is_accepted =
            |evidence: &Evidence| has_accepted_contract_evidence(std::slice::from_ref(evidence), snapshot);
        unresolved_business_contracts(self.model, &references.context_ids).is_empty()
            && references.context_ids.iter().all(|id| {
                self.contexts.get(id).is_some_and(|context| states(context.source_verdict, &context.evidence))
            })
            && references.rule_ids.iter().all(|id| {
                self.rules.get(id).is_some_and(|rule| {
                    references.context_ids.contains(&rule.context_id)
                        && states(rule.source_verdict, &rule.evidence)
                        && rule.realizations.iter().all(is_accepted)
                })
            })
    }

    /// Whether the step's rules lie within its contexts, and each decision record it works by realizes one of its
    /// contracts.
    fn permits(&self, step: &WorkflowStep) -> bool {
        let is_within = |id| self.rules.get(id).is_some_and(|rule| step.context_ids.contains(&rule.context_id));
        if !step.rule_ids.iter().all(is_within) {
            return false;
        }
        let realizations = self.realizations(step);
        step.context_ids.is_empty()
            || step.adr_paths.iter().all(|path| realizations.iter().any(|evidence| evidence.path == *path))
    }

    /// What realizes the rules, steps and handoffs the step works: its rules, or every one of its contexts when it names
    /// no rule.
    fn realizations(&self, step: &WorkflowStep) -> Vec<&'a Evidence> {
        let rules = self.model.rules.iter().map(|rule| (&rule.id, &rule.context_id, &rule.realizations));
        let steps = self.model.steps.iter().map(|step| (&step.id, &step.context_id, &step.realizations));
        let handoffs =
            self.model.handoffs.iter().map(|handoff| (&handoff.id, &handoff.context_id, &handoff.realizations));
        let is_worked = |id, context_id| match step.rule_ids.as_slice() {
            [] => step.context_ids.contains(context_id),
            rules => rules.contains(id),
        };
        let elements = rules.chain(steps).chain(handoffs);
        elements.filter(|(id, context_id, _)| is_worked(id, context_id)).flat_map(|(_, _, found)| found).collect()
    }
}
