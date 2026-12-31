use std::collections::{HashMap, HashSet};

use cruntime::{RuntimeSnapshot, RuntimeSnapshotFile};
use cstore::{
    BusinessHandoff, BusinessRule, BusinessScenario, BusinessStep, DevelopmentCheck, Evidence, Importance,
    Ontology, OntologyStatus, ScenarioVerificationKind, SharedWorkScope, SourceVerdict, TierFactsBoundariesSource,
    WorkScope,
};
use domain::REQUEST_STATEMENT_PATH;

use super::evidence::Sources;
use super::meaning::adopted_meaning_differences;
use super::model::{Element, Model, Term, conflicting_meaning, model_problems, rules_by_id, steps_by_id};
use super::statement::cites_statement;
use crate::repeats::{distinct, repeats};
use crate::text::is_space;

// Problems a scope has because of what the project's setup gave the analysis rather than of what it selected.

/// The ontology is on and the analysis had no model adopted for its baseline and source.
pub const MODEL_NOT_ADOPTED: &str = "현재 기준선과 소스에 대응하는 채택 업무 모델을 확인해야 합니다.";
/// The scope's basis is not the one the project's ontology setting gives now.
pub const BASIS_CHANGED: &str = "현재 온톨로지 사용 설정과 작업 범위의 근거 종류가 다릅니다.";
/// The scope's importance is unknown or its evidence does not hold in the fixed source.
pub const IMPORTANCE_UNEVIDENCED: &str = "영향 중요도의 현재 근거를 확인해야 합니다.";

/// What a work scope is judged against. The controller supplies it, never the analysis.
#[derive(Clone, Copy)]
pub struct Context<'a> {
    /// The exact repository bytes the controller fixed, not a local checkout or model output.
    pub snapshot: &'a RuntimeSnapshot,
    pub baseline_id: &'a str,
    /// The project's current setting.
    pub ontology_enabled: bool,
    /// The project's adopted model.
    pub ontology: Option<&'a Ontology>,
    pub affected_paths: &'a [String],
    pub importance: Importance,
    pub checks: &'a [DevelopmentCheck],
    /// The fixed request revision as citable business-statement evidence. Without it only repository evidence is
    /// accepted.
    pub statement: Option<&'a RuntimeSnapshotFile>,
    /// What currently approved decisions cover. It is supplied before code dispatch, and absent while the realizing
    /// decision is still pending, which keeps statement-only meaning out of code work.
    pub approved_scope: Option<&'a ApprovedScope>,
}

/// The boundaries, rules and handoffs that currently approved decisions cover.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApprovedScope {
    pub context_ids: HashSet<String>,
    pub rule_ids: HashSet<String>,
    pub handoff_ids: HashSet<String>,
}

/// Lists what keeps the business meaning a work scope selects from code work, each problem once. A missing scope, as
/// historical records have, is incomplete.
///
/// An enabled ontology requires the current adopted model; a disabled one uses only cited source bytes. Every affected
/// boundary needs a work unit and a rule, and with the ontology disabled at least one of its terms quoted from the
/// fixed source. Meaning that code and approved documents state differently is asked as a conflict to decide, not as
/// missing evidence. A request statement may propose rules, flows and examples inside an evidenced boundary, or a new
/// boundary with its terms and work; that meaning waits for the decision that confirms it, and once the approved scope
/// is supplied it must be covered there.
///
/// Dispatch must first compare stored source and model revisions with current canonical state and supply the current
/// snapshot; nothing here fetches the branch.
pub fn problems(scope: Option<&WorkScope>, context: &Context) -> Vec<String> {
    let Some(scope) = scope else {
        return vec!["업무 경계·규칙·인계·시나리오를 연결한 작업 범위가 없습니다.".to_owned()];
    };
    if !is_well_formed(scope) {
        return vec!["작업 범위의 구조와 허용된 필드를 확인해야 합니다.".to_owned()];
    }
    let mut judge = Judge::new(scope, *context);
    judge.meaning();
    judge.statement_limits();
    judge.claims();
    judge.basis();
    if context.ontology_enabled {
        judge.adopted_model();
    }
    if let Some(approved) = context.approved_scope {
        judge.approval(approved);
    }
    judge.selection();
    for unit in &scope.work_units {
        judge.unit(unit);
    }
    for handoff in &scope.handoffs {
        judge.handoff(handoff);
    }
    for shared in &scope.shared_scope {
        if !judge.is_shared_soundly(shared) {
            judge.problem(format!("공통 범위의 책임·규칙·경로 대응을 확인해야 합니다: {}", shared.id));
        }
    }
    judge.affected_paths();
    for scenario in &scope.scenarios {
        judge.scenario(scenario);
    }
    distinct(judge.problems)
}

/// Whether the work scope keeps the runtime contract's structure and allowed values.
fn is_well_formed(scope: &WorkScope) -> bool {
    jsjson::to_value(scope).is_ok_and(|value| cruntime::check("workScope", &value).is_ok())
}

const fn importance_rank(importance: Importance) -> u8 {
    match importance {
        Importance::Low => 0,
        Importance::Medium => 1,
        Importance::High => 2,
        Importance::Unknown => 3,
    }
}

/// Judges one work scope and gathers its problems.
pub(super) struct Judge<'a> {
    pub(super) scope: &'a WorkScope,
    pub(super) context: Context<'a>,
    /// The repository files, which alone show a contract, a check method or an importance.
    pub(super) sources: Sources<'a>,
    /// The repository files and the request statement, which business meaning may cite.
    meaning_sources: Sources<'a>,
    /// The boundaries the request proposes, which only a confirmed decision makes work scope.
    proposed: HashSet<&'a str>,
    pub(super) rules: HashMap<&'a str, &'a BusinessRule>,
    pub(super) steps: HashMap<&'a str, &'a BusinessStep>,
    pub(super) handoffs: HashMap<&'a str, &'a BusinessHandoff>,
    problems: Vec<String>,
}

impl<'a> Judge<'a> {
    fn new(scope: &'a WorkScope, context: Context<'a>) -> Judge<'a> {
        let files = &context.snapshot.files;
        let mut judge = Judge {
            scope,
            context,
            sources: Sources::new(files),
            meaning_sources: Sources::new(files.iter().chain(context.statement)),
            proposed: HashSet::new(),
            rules: rules_by_id(&scope.rules),
            steps: steps_by_id(&scope.steps),
            handoffs: scope.handoffs.iter().map(|handoff| (handoff.id.as_str(), handoff)).collect(),
            problems: Vec::new(),
        };
        let proposed = scope.contexts.iter().filter(|context| judge.is_stated(&context.evidence));
        judge.proposed = proposed.map(|context| context.id.as_str()).collect();
        judge
    }

    pub(super) fn problem(&mut self, text: impl Into<String>) {
        self.problems.push(text.into());
    }

    /// Whether the evidence cites the request statement, and there is one.
    fn is_stated(&self, evidence: &[Evidence]) -> bool {
        self.context.statement.is_some() && cites_statement(evidence)
    }

    /// Whether the element's realizing contract waits for the decision that confirms the request's statement.
    pub(super) fn is_pending(&self, element: &Element) -> bool {
        self.is_stated(element.evidence) && element.realizations.is_empty()
    }

    fn is_proposed(&self, context_id: &str) -> bool {
        self.proposed.contains(context_id)
    }

    pub(super) fn has_context(&self, id: &str) -> bool {
        self.scope.contexts.iter().any(|context| context.id == id)
    }

    pub(super) fn is_affected(&self, path: &String) -> bool {
        self.context.affected_paths.contains(path)
    }

    /// Checks that a claim holds in the fixed source and that its meaning is settled.
    pub(super) fn claim(&mut self, label: &str, evidence: &[Evidence], verdict: Option<SourceVerdict>) {
        if !self.meaning_sources.valid(evidence) || verdict == Some(SourceVerdict::Unconfirmed) {
            self.problem(format!("현재 근거 또는 의미 확인이 필요합니다: {label}"));
        }
        if verdict == Some(SourceVerdict::Conflicting) {
            self.problem(conflicting_meaning(label));
        }
    }

    /// The scope's own uncertainties, then what its business model lacks.
    fn meaning(&mut self) {
        self.problems.extend_from_slice(&self.scope.uncertainties);
        let concepts = self.scope.concepts.iter();
        let terms: Vec<Term> =
            concepts.map(|concept| Term { id: &concept.id, context_id: Some(&concept.context_id) }).collect();
        let pending = |element: &Element| self.is_pending(element);
        let problems = model_problems(&self.scope.into(), &terms, &[], &self.meaning_sources, pending);
        self.problems.extend(problems);
    }

    /// The request statement alone sets no boundary, term or work, except those of a boundary it proposes.
    fn statement_limits(&mut self) {
        let scope = self.scope;
        if self.context.statement.is_some() && self.sources.has(REQUEST_STATEMENT_PATH) {
            self.problem("요청 진술 근거와 같은 저장소 경로가 있어 근거를 구분할 수 없습니다.");
        }
        let concepts = scope.concepts.iter().map(|concept| (&concept.id, &concept.evidence, &concept.context_id));
        let units = scope.work_units.iter().map(|unit| (&unit.id, &unit.evidence, &unit.context_id));
        for (id, evidence, context_id) in concepts.chain(units) {
            if self.is_stated(evidence) && !self.is_proposed(context_id) {
                self.statement_only(id);
            }
        }
        for shared in &scope.shared_scope {
            if self.is_stated(&shared.evidence) {
                self.statement_only(&shared.id);
            }
        }
        for element in Model::from(scope).contract_elements() {
            if element.context_id.is_some_and(|context| self.is_proposed(context)) && !self.is_pending(&element) {
                self.problem(format!(
                    "제안 업무 경계의 규칙·단계·인계는 요청 진술을 근거로 결정 확인을 기다려야 합니다: {}",
                    element.id
                ));
            }
        }
    }

    fn statement_only(&mut self, id: &str) {
        self.problem(format!("업무 경계·용어·작업 범위는 요청 진술만으로 정할 수 없습니다: {id}"));
    }

    fn claims(&mut self) {
        let scope = self.scope;
        let concepts = scope.concepts.iter().map(|item| (&item.id, &item.evidence, Some(item.source_verdict)));
        self.claim_each("용어", concepts);
        let units = scope.work_units.iter().map(|item| (&item.id, &item.evidence, Some(item.source_verdict)));
        self.claim_each("작업", units);
        let shared = scope.shared_scope.iter().map(|item| (&item.id, &item.evidence, Some(item.source_verdict)));
        self.claim_each("공통 범위", shared);
        let scenarios = scope.scenarios.iter().map(|item| (&item.id, &item.evidence, None));
        self.claim_each("시나리오", scenarios);
    }

    fn claim_each<'c>(
        &mut self,
        group: &str,
        claims: impl Iterator<Item = (&'c String, &'c Vec<Evidence>, Option<SourceVerdict>)> + Clone,
    ) {
        if repeats(claims.clone().map(|(id, ..)| id)) {
            self.problem(format!("{group} 식별자가 중복됩니다."));
        }
        for (id, evidence, verdict) in claims {
            self.claim(&format!("{group} {id}"), evidence, verdict);
        }
    }

    fn basis(&mut self) {
        let basis = if self.context.ontology_enabled {
            TierFactsBoundariesSource::Ontology
        } else {
            TierFactsBoundariesSource::Source
        };
        if self.scope.basis != basis {
            self.problem(BASIS_CHANGED);
        }
        let importance = self.context.importance;
        if !self.sources.valid(&self.scope.importance_evidence) || importance == Importance::Unknown {
            self.problem(IMPORTANCE_UNEVIDENCED);
        }
        for concept in &self.scope.concepts {
            if concept.importance == Importance::Unknown
                || importance_rank(concept.importance) > importance_rank(importance)
            {
                self.problem(format!(
                    "업무 용어의 중요도를 낮추거나 미확인으로 사용할 수 없습니다: {}",
                    concept.id
                ));
            }
        }
    }

    /// The model adopted for the baseline and source, whose meaning the scope must keep.
    fn adopted_model(&mut self) {
        let current = self.context.ontology.filter(|ontology| {
            ontology.status == OntologyStatus::Adopted
                && ontology.adopted_by.as_deref().is_some_and(|by| !by.is_empty())
                && ontology.baseline_id == self.context.baseline_id
                && ontology.source_sha == self.context.snapshot.sha
                && ontology.business_model.is_some()
        });
        let Some(ontology) = current else { return self.problem(MODEL_NOT_ADOPTED) };
        let differences = adopted_meaning_differences(self.scope, ontology, |evidence| self.is_stated(evidence));
        self.problems.extend(differences);
        let selected: HashSet<&str> = ontology
            .concepts
            .iter()
            .filter(|concept| self.has_context(concept.context_id.as_deref().unwrap_or_default()))
            .map(|concept| concept.id.as_str())
            .collect();
        for relation in &ontology.relations {
            if selected.contains(relation.from.as_str()) || selected.contains(relation.to.as_str()) {
                let label = format!("업무 용어 관계 {} → {}", relation.from, relation.to);
                self.claim(&label, &relation.evidence, Some(relation.source_verdict));
            }
        }
        self.problems.extend_from_slice(&ontology.uncertainties);
    }

    /// Every meaning the request only states must be covered by an approved decision.
    fn approval(&mut self, approved: &ApprovedScope) {
        let scope = self.scope;
        for context in &scope.contexts {
            if self.is_stated(&context.evidence) && !approved.context_ids.contains(&context.id) {
                self.problem(format!("승인한 결정이 포함하지 않은 제안 업무 경계입니다: {}", context.id));
            }
        }
        for rule in &scope.rules {
            if self.is_pending(&rule.into()) && !approved.rule_ids.contains(&rule.id) {
                self.problem(format!("승인한 결정이 포함하지 않은 요청 진술 규칙입니다: {}", rule.id));
            }
        }
        for handoff in &scope.handoffs {
            if self.is_pending(&handoff.into()) && !approved.handoff_ids.contains(&handoff.id) {
                self.problem(format!("승인한 결정이 포함하지 않은 요청 진술 인계입니다: {}", handoff.id));
            }
        }
        for step in &scope.steps {
            let covered =
                !step.rule_ids.is_empty() && step.rule_ids.iter().all(|id| approved.rule_ids.contains(id));
            if self.is_pending(&step.into()) && !covered {
                self.problem(format!("승인한 결정이 포함하지 않은 요청 진술 단계입니다: {}", step.id));
            }
        }
    }

    /// Every selected boundary, rule and step has work that owns it, and every rule a scenario that observes it.
    fn selection(&mut self) {
        let scope = self.scope;
        let units = &scope.work_units;
        if scope.rules.is_empty() || scope.steps.is_empty() || units.is_empty() {
            self.problem("영향받는 업무 규칙·단계와 담당 작업을 확인해야 합니다.");
        }
        if scope.scenarios.is_empty() {
            self.problem("업무 규칙과 인계를 관찰할 시나리오가 없습니다.");
        }
        for context in &scope.contexts {
            if !units.iter().any(|unit| unit.context_id == context.id)
                || !scope.rules.iter().any(|rule| rule.context_id == context.id)
            {
                self.problem(format!("업무 경계의 규칙과 담당 책임이 빠졌습니다: {}", context.id));
            }
            // Without an adopted model, each affected boundary is identified by at least one of its own terms quoted
            // from the fixed source. A proposed boundary has no source yet: the request statement evidences it.
            let has_sourced_term = || {
                let mut concepts = scope.concepts.iter();
                concepts.any(|concept| concept.context_id == context.id && self.sources.valid(&concept.evidence))
            };
            if !self.context.ontology_enabled && !self.is_proposed(&context.id) && !has_sourced_term() {
                self.problem(format!("업무 경계의 근거 있는 용어가 없습니다: {}", context.id));
            }
        }
        for rule in &scope.rules {
            if !units.iter().any(|unit| unit.context_id == rule.context_id && unit.rule_ids.contains(&rule.id)) {
                self.problem(format!("업무 규칙을 담당하는 작업이 없습니다: {}", rule.id));
            }
            let follows =
                |id: &String| self.steps.get(id.as_str()).is_some_and(|step| step.rule_ids.contains(&rule.id));
            if !rule.step_ids.iter().all(follows) {
                self.problem(format!("업무 규칙과 적용 단계의 대응이 맞지 않습니다: {}", rule.id));
            }
            if !scope.scenarios.iter().any(|scenario| scenario.rule_ids.contains(&rule.id)) {
                self.problem(format!("업무 규칙의 관찰 시나리오가 없습니다: {}", rule.id));
            }
        }
        for step in &scope.steps {
            if !units.iter().any(|unit| unit.context_id == step.context_id && unit.step_ids.contains(&step.id)) {
                self.problem(format!("업무 단계를 담당하는 작업이 없습니다: {}", step.id));
            }
        }
    }

    /// The work of both steps of a handoff takes it on, the receiving one behind its condition, and a scenario
    /// observes it.
    fn handoff(&mut self, handoff: &BusinessHandoff) {
        let step = |id: &String| self.steps.get(id.as_str()).copied();
        let (Some(from), Some(to)) = (step(&handoff.from_step_id), step(&handoff.to_step_id)) else { return };
        let units = &self.scope.work_units;
        for step in [from, to] {
            if !units.iter().any(|unit| unit.step_ids.contains(&step.id) && unit.handoff_ids.contains(&handoff.id))
            {
                self.problem(format!("인계를 담당하는 양쪽 작업의 대응이 빠졌습니다: {}/{}", handoff.id, step.id));
            }
        }
        let waits = units.iter().filter(|unit| unit.step_ids.contains(&to.id)).any(|unit| {
            unit.preconditions.iter().any(|item| item.step_id == from.id && item.condition == handoff.condition)
        });
        if !waits {
            self.problem(format!("허용된 인계 조건을 수신 작업의 선행 조건으로 확인해야 합니다: {}", handoff.id));
        }
        if !self.scope.scenarios.iter().any(|scenario| scenario.handoff_ids.contains(&handoff.id)) {
            self.problem(format!("인계의 관찰 시나리오가 없습니다: {}", handoff.id));
        }
    }

    /// Whether shared work names distinct boundaries, rules and paths, each rule belongs to one of the boundaries and
    /// each boundary has one of the rules, and every path is affected.
    fn is_shared_soundly(&self, shared: &SharedWorkScope) -> bool {
        let owner = |rule: &String| self.rules.get(rule.as_str()).map(|rule| &rule.context_id);
        [&shared.context_ids, &shared.rule_ids, &shared.allowed_paths]
            .into_iter()
            .all(|names| !names.is_empty() && !repeats(names))
            && shared.context_ids.iter().all(|id| self.has_context(id))
            && shared
                .rule_ids
                .iter()
                .all(|rule| owner(rule).is_some_and(|owner| shared.context_ids.contains(owner)))
            && shared.context_ids.iter().all(|id| shared.rule_ids.iter().any(|rule| owner(rule) == Some(id)))
            && shared.allowed_paths.iter().all(|path| self.is_affected(path))
    }

    /// Every affected path has work that owns it, and one owned by several boundaries is shared between them.
    fn affected_paths(&mut self) {
        let scope = self.scope;
        if repeats(self.context.affected_paths) {
            self.problem("영향 경로가 중복됩니다.");
        }
        for path in self.context.affected_paths {
            let units = scope.work_units.iter().filter(|unit| unit.allowed_paths.contains(path));
            let owners: HashSet<&String> = units.map(|unit| &unit.context_id).collect();
            if owners.is_empty() {
                self.problem(format!("영향 경로를 담당하는 작업이 없습니다: {path}"));
            }
            let is_shared = scope.shared_scope.iter().any(|shared| {
                shared.allowed_paths.contains(path) && owners.iter().all(|owner| shared.context_ids.contains(owner))
            });
            if owners.len() > 1 && !is_shared {
                self.problem(format!("공통 변경 경로의 책임과 영향 근거가 빠졌습니다: {path}"));
            }
        }
    }

    fn scenario(&mut self, scenario: &BusinessScenario) {
        let BusinessScenario { id, rule_ids, handoff_ids, check_refs, .. } = scenario;
        let checks = self.context.checks;
        if rule_ids.is_empty()
            || [rule_ids, handoff_ids, check_refs].into_iter().any(repeats)
            || !rule_ids.iter().all(|rule| self.rules.contains_key(rule.as_str()))
            || !handoff_ids.iter().all(|handoff| self.handoffs.contains_key(handoff.as_str()))
        {
            self.problem(format!("시나리오의 업무 규칙·인계 대응이 맞지 않습니다: {id}"));
        }
        // Without registered checks a scenario need not name one, but it cannot make one up.
        let is_registered = |name: &String| checks.iter().filter(|check| check.name == *name).count() == 1;
        if (!checks.is_empty() && check_refs.is_empty()) || !check_refs.iter().all(is_registered) {
            self.problem(format!("시나리오가 참조하는 등록 검사를 확인해야 합니다: {id}"));
        }
        self.verification(scenario);
        for handoff_id in handoff_ids {
            let Some(handoff) = self.handoffs.get(handoff_id.as_str()) else { continue };
            let covers = |step: &String| {
                let step = self.steps.get(step.as_str());
                step.is_some_and(|step| {
                    !step.rule_ids.is_empty() && step.rule_ids.iter().all(|rule| rule_ids.contains(rule))
                })
            };
            if !covers(&handoff.from_step_id) || !covers(&handoff.to_step_id) {
                self.problem(format!("인계 시나리오에 양쪽 업무 규칙이 빠졌습니다: {id}/{handoff_id}"));
            }
        }
    }

    /// Judges a scenario's method before the merge: a checkable method names its check, interface or CI and cites the
    /// bytes that show it is possible, and a scenario that cannot run before the merge says why.
    ///
    /// The basis is the fixed repository, since a request statement cannot show that a check or an interface exists.
    /// Only the new test of a project without registered checks, whose interface the work itself creates, may cite the
    /// request statement. Whether the method passes is decided by the evaluation.
    fn verification(&mut self, scenario: &BusinessScenario) {
        let method = &scenario.verification;
        let is_described = !method.detail.chars().all(is_space);
        if method.kind == ScenarioVerificationKind::NotCheckable {
            if !is_described {
                self.problem(format!(
                    "병합 전 검사 불가로 표시한 시나리오의 이유를 확인해야 합니다: {}",
                    scenario.id
                ));
            }
            if !method.evidence.is_empty() && !self.sources.valid(&method.evidence) {
                self.problem(format!(
                    "시나리오의 검사 방법 근거를 현재 저장소에서 확인해야 합니다: {}",
                    scenario.id
                ));
            }
            return;
        }
        let creates_interface = self.context.checks.is_empty() && method.kind == ScenarioVerificationKind::NewTest;
        let sources = if creates_interface { &self.meaning_sources } else { &self.sources };
        if !is_described || !sources.valid(&method.evidence) {
            self.problem(format!(
                "시나리오의 병합 전 검사 방법과 그것이 가능하다는 저장소 근거를 확인해야 합니다: {}",
                scenario.id
            ));
        }
    }
}
