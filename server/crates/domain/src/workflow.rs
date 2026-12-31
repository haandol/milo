use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::Hash;

use base::Result;
use cruntime::{Limits, WorkflowEntry, WorkflowHandoff, WorkflowStepPrecondition, WorkflowStepStopRule};
use jsjson::{Value, is_space};

use crate::{
    CheckIdentity, CheckResult, Code, DevelopmentCheck, REQUEST_STATEMENT_PATH, change_checks_held, check_identity,
    development_checks_passed, ensure, fail,
};

pub use cruntime::WorkflowStep;

/// A kind of task, and the stage of the work a workflow step belongs to.
pub type Stage = cruntime::RuntimeReviewEvidenceSessionProfileStage;

/// The within-stage workflow graph a profile freezes: an entry step per stage, the steps with their observable
/// contracts, and the handoffs between steps of one stage. Its guards name controller obligations and confer no
/// authority.
pub type WorkflowDefinition = cruntime::Workflow;

/// What the controller observed of one executed step: the artifacts actually available and produced, and the checks
/// actually executed, never a model's claimed workflow trace.
pub type WorkflowObservation = cruntime::RuntimeWorkflowObservation;

/// What a workflow is judged against: the profile's stages, registered checks and limits, and its explicit workflow.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkflowProfile {
    pub stages: Vec<Stage>,
    pub checks: Vec<DevelopmentCheck>,
    pub limits: Limits,
    /// None means the profile has none, and the built-in contracts of its stages and checks apply; any value, JSON null
    /// included, must be a valid workflow.
    pub workflow: Option<Value>,
}

/// Why a profile, or its explicit workflow, does not match the runtime contract's structure. It is a structural fault and
/// not a public failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MalformedProfile(pub String);

impl fmt::Display for MalformedProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the workflow profile does not match the contract: {}", self.0)
    }
}

impl std::error::Error for MalformedProfile {}

/// What every step of a stage must keep, beyond what every step of any stage must (the `COMMON_` lists).
struct StageContract {
    purpose: &'static str,
    responsibility: &'static str,
    inputs: &'static [&'static str],
    outputs: &'static [&'static str],
    preconditions: &'static [WorkflowStepPrecondition],
    stop_rules: &'static [WorkflowStepStopRule],
}

const COMMON_INPUTS: [&str; 2] = ["fixed_source", "fixed_profile"];

const COMMON_PRECONDITIONS: [WorkflowStepPrecondition; 4] = [
    WorkflowStepPrecondition::CurrentAuthority,
    WorkflowStepPrecondition::FixedBasis,
    WorkflowStepPrecondition::CurrentMergePolicy,
    WorkflowStepPrecondition::CumulativeBudget,
];

const COMMON_STOP_RULES: [WorkflowStepStopRule; 7] = [
    WorkflowStepStopRule::AuthorityLost,
    WorkflowStepStopRule::ProjectInactive,
    WorkflowStepStopRule::Cancelled,
    WorkflowStepStopRule::BasisChanged,
    WorkflowStepStopRule::BudgetExhausted,
    WorkflowStepStopRule::TerminationUnknown,
    WorkflowStepStopRule::OutcomeUnknown,
];

const CHANGE_CANDIDATE: &str = "change_candidate";

impl StageContract {
    fn inputs(&self) -> Vec<&'static str> {
        [&COMMON_INPUTS, self.inputs].concat()
    }

    fn preconditions(&self) -> Vec<WorkflowStepPrecondition> {
        [&COMMON_PRECONDITIONS, self.preconditions].concat()
    }

    fn stop_rules(&self) -> Vec<WorkflowStepStopRule> {
        [&COMMON_STOP_RULES, self.stop_rules].concat()
    }
}

const fn stage_contract(stage: Stage) -> StageContract {
    match stage {
        Stage::Baseline => StageContract {
            purpose: "기존 결정과 개발 지침을 검토 가능한 기준선 후보로 보존한다.",
            responsibility: "고정한 소스 전체의 검토 범위와 기준선 후보를 반환한다.",
            inputs: &[],
            outputs: &["baseline_candidate", "coverage"],
            preconditions: &[],
            stop_rules: &[],
        },
        Stage::Ontology => StageContract {
            purpose: "채택된 기준선의 업무 의미를 근거가 있는 모델 후보로 전달한다.",
            responsibility: "고정한 기준선과 소스에 대응하는 온톨로지 후보와 근거를 반환한다.",
            inputs: &["adopted_baseline"],
            outputs: &["ontology_candidate", "source_evidence"],
            preconditions: &[WorkflowStepPrecondition::AdoptedBaseline, WorkflowStepPrecondition::OntologyEnabled],
            stop_rules: &[],
        },
        Stage::Analysis => StageContract {
            purpose: "요청과 기존 계약의 차이를 분류하고 확인할 범위를 전달한다.",
            responsibility: "고정 요청의 분석 결과와 소스 근거, 검사 후보를 반환한다.",
            inputs: &["adopted_baseline", "fixed_request", "fixed_ontology"],
            outputs: &["analysis", "source_evidence", "check_candidates"],
            preconditions: &[WorkflowStepPrecondition::AdoptedBaseline],
            stop_rules: &[],
        },
        Stage::Decision => StageContract {
            purpose: "새 계약이나 계약 변경을 사용자가 검토할 결정 후보로 만든다.",
            responsibility: "분석에 대응하는 결정 후보와 관찰 기준, 선행 결정 참조를 반환한다.",
            inputs: &["adopted_baseline", "fixed_request", "fixed_ontology", "fixed_analysis"],
            outputs: &["decision_candidate", "verification", "prerequisites"],
            preconditions: &[WorkflowStepPrecondition::AdoptedBaseline, WorkflowStepPrecondition::AnalyzedRequest],
            stop_rules: &[],
        },
        Stage::Change => StageContract {
            purpose: "승인된 범위의 실제 변경과 같은 변경에서 실행한 개발 검사 결과를 전달한다.",
            responsibility: "고정 분석과 필요한 결정 승인을 확인하고 변경 후보, 검사 결과와 범위 결과를 반환한다.",
            inputs: &[
                "adopted_baseline",
                "fixed_request",
                "fixed_ontology",
                "fixed_analysis",
                "decision_approvals",
            ],
            outputs: &[CHANGE_CANDIDATE, "development_check_results", "change_scope"],
            preconditions: &[
                WorkflowStepPrecondition::AdoptedBaseline,
                WorkflowStepPrecondition::AnalyzedRequest,
                WorkflowStepPrecondition::ApprovalOnNewContract,
                WorkflowStepPrecondition::RegisteredDevelopmentChecks,
            ],
            stop_rules: &[
                WorkflowStepStopRule::ApprovalMissing,
                WorkflowStepStopRule::CheckFailed,
                WorkflowStepStopRule::ScopeChanged,
            ],
        },
        Stage::Review => StageContract {
            purpose: "고정 실행의 관찰 근거를 검토하고 의미 변경 후보를 반환한다.",
            responsibility: "업무 경계와 인계·검사·중단을 대조하며 어떤 대상도 승인하지 않는다.",
            inputs: &["fixed_review"],
            outputs: &["review_candidate"],
            preconditions: &[],
            stop_rules: &[],
        },
    }
}

/// The stage whose step alone may produce the candidate artifact; None for an artifact that is no candidate.
fn candidate_stage(artifact: &str) -> Option<Stage> {
    match artifact {
        "baseline_candidate" => Some(Stage::Baseline),
        "ontology_candidate" => Some(Stage::Ontology),
        "analysis" => Some(Stage::Analysis),
        "decision_candidate" => Some(Stage::Decision),
        CHANGE_CANDIDATE => Some(Stage::Change),
        "review_candidate" => Some(Stage::Review),
        _ => None,
    }
}

/// Whether the artifact is an output of other stages' contracts alone: the runner derives it only in a step of theirs.
fn derived_elsewhere(artifact: &str, stage: Stage) -> bool {
    let derives = |stage| stage_contract(stage).outputs.contains(&artifact);
    !derives(stage) && Stage::ALL.iter().any(|other| derives(*other))
}

fn holds_change(artifacts: &[String]) -> bool {
    artifacts.iter().any(|artifact| artifact == CHANGE_CANDIDATE)
}

/// Whether an artifact is a canonical input some stage contract receives; a step can never mint one.
fn canonical_input(artifact: &str) -> bool {
    COMMON_INPUTS.contains(&artifact)
        || Stage::ALL.iter().any(|stage| stage_contract(*stage).inputs.contains(&artifact))
}

/// The built-in workflow of the stages and checks: one step per stage with its stage contract, the change step requiring
/// every registered check, and no handoffs. Each entry describes one finite task iteration; retry admission and cumulative
/// limits stay with the controller.
pub fn default_workflow(stages: &[Stage], checks: &[DevelopmentCheck]) -> WorkflowDefinition {
    let step = |stage: Stage| {
        let contract = stage_contract(stage);
        let required = if stage == Stage::Change { checks } else { &[] };
        WorkflowStep {
            id: stage.into(),
            purpose: contract.purpose.to_owned(),
            responsibility: contract.responsibility.to_owned(),
            inputs: owned(contract.inputs()),
            outputs: owned(contract.outputs.to_vec()),
            preconditions: contract.preconditions(),
            stop_rules: contract.stop_rules(),
            required_checks: required
                .iter()
                .map(|check| DevelopmentCheck {
                    name: check.name.clone(),
                    command: check.command.clone(),
                    ..Default::default()
                })
                .collect(),
            ..WorkflowStep::new(stage)
        }
    };
    WorkflowDefinition {
        entries: stages.iter().map(|stage| WorkflowEntry { stage: *stage, step_id: (*stage).into() }).collect(),
        steps: stages.iter().map(|stage| step(*stage)).collect(),
        ..Default::default()
    }
}

fn owned(texts: Vec<&str>) -> Vec<String> {
    texts.into_iter().map(str::to_owned).collect()
}

fn malformed(reason: impl fmt::Display) -> MalformedProfile {
    MalformedProfile(reason.to_string())
}

/// Checks a value against the named contract document, as the profile's structure requires.
fn conform(name: &str, value: &impl serde::Serialize) -> Result<(), MalformedProfile> {
    let value = jsjson::to_value(value).map_err(malformed)?;
    cruntime::check(name, &value).map_err(malformed)
}

/// Reads a workflow, checking the contract's structure and the rules it states only in code: a step's purpose and
/// responsibility say something, and its contract paths are relative repository paths.
fn parse_workflow(value: Value) -> Result<WorkflowDefinition, MalformedProfile> {
    cruntime::check("workflow", &value).map_err(malformed)?;
    let workflow: WorkflowDefinition = jsjson::from_value(value).map_err(malformed)?;
    for step in &workflow.steps {
        if blank(&step.purpose) || blank(&step.responsibility) {
            return Err(malformed("a step's purpose or responsibility is blank"));
        }
        if !step.adr_paths.iter().all(|path| repository_path(path)) {
            return Err(malformed("a step's contract path is not a relative repository path"));
        }
    }
    let referenced = workflow.references.iter().flat_map(|references| &references.adrs);
    if !referenced.into_iter().all(|adr| adr.path == REQUEST_STATEMENT_PATH || repository_path(&adr.path)) {
        return Err(malformed("a contract reference is not a relative repository path"));
    }
    Ok(workflow)
}

fn blank(text: &str) -> bool {
    text.chars().all(|character| is_space(u32::from(character)))
}

/// Whether the path is a relative repository path: no leading slash, no backslash, no empty, `.` or `..` segment and no
/// control character.
fn repository_path(path: &str) -> bool {
    !path.contains(|character: char| character == '\\' || character < ' ')
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

fn unique<T: Eq + Hash>(values: impl IntoIterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    values.into_iter().all(|value| seen.insert(value))
}

/// Whether `actual` holds every required value.
fn includes_all<T: PartialEq<U>, U>(actual: &[T], required: &[U]) -> bool {
    required.iter().all(|value| actual.iter().any(|held| held == value))
}

/// How many times each check occurs.
fn occurrences(checks: &[DevelopmentCheck]) -> HashMap<CheckIdentity<'_>, usize> {
    let mut counts = HashMap::new();
    for check in checks {
        *counts.entry(check_identity(&check.name, &check.command)).or_default() += 1;
    }
    counts
}

/// The workflow the profile permits, or why it permits none. A profile without a workflow uses its stages' built-in
/// contracts; an explicit malformed graph is never replaced by them. A profile or workflow whose structure does not match
/// the contract fails with [`MalformedProfile`]; a structurally valid graph that breaks a workflow rule fails with
/// [`Code::InvalidInput`].
///
/// Every step keeps its stage's mandatory inputs, guards and stop rules, references only what the workflow declares,
/// and produces no built-in artifact of another stage and no canonical input. Entry steps take exactly their stage
/// contract's inputs and have no incoming handoff; every other step is reached by handoffs within one stage that supply
/// its inputs. Every terminal step yields its stage contract's outputs, and a terminal change step holds every
/// registered check occurrence on every permitted path: check evidence is intersected at joins and invalidated by
/// another change, so a passing branch cannot hide an unchecked path. A cycle, even one with an exit, is refused; retry
/// uses the bounded controller.
pub fn validate_workflow(profile: &WorkflowProfile) -> Result<WorkflowDefinition> {
    for check in &profile.checks {
        conform("check", check)?;
    }
    conform("limits", &profile.limits)?;
    ensure(unique(&profile.stages), Code::InvalidInput)?;
    let workflow = match &profile.workflow {
        Some(workflow) => workflow.clone(),
        None => jsjson::to_value(&default_workflow(&profile.stages, &profile.checks)).map_err(malformed)?,
    };
    let workflow = parse_workflow(workflow)?;
    ensure(permitted(profile, &workflow), Code::InvalidInput)?;
    Ok(workflow)
}

/// Whether the structurally valid workflow keeps every rule [`validate_workflow`] states.
fn permitted(profile: &WorkflowProfile, workflow: &WorkflowDefinition) -> bool {
    let graph = Graph::new(profile, workflow);
    graph.steps.len() == workflow.steps.len()
        && entries_hold(&graph)
        && workflow.handoffs.iter().all(|edge| handoff_holds(edge, &graph))
        && unique(workflow.handoffs.iter().map(|edge| (&edge.from, &edge.to)))
        && references_hold(workflow)
        && workflow.steps.iter().all(|step| step_holds(step, &graph))
        && paths_hold(&graph)
}

/// A workflow by step, and the profile it is judged against.
struct Graph<'a> {
    profile: &'a WorkflowProfile,
    /// How many times the profile registers each check.
    registered: HashMap<CheckIdentity<'a>, usize>,
    workflow: &'a WorkflowDefinition,
    steps: HashMap<&'a str, &'a WorkflowStep>,
    entries: HashSet<&'a str>,
    incoming: HashMap<&'a str, Vec<&'a WorkflowHandoff>>,
    outgoing: HashMap<&'a str, Vec<&'a WorkflowHandoff>>,
}

impl<'a> Graph<'a> {
    fn new(profile: &'a WorkflowProfile, workflow: &'a WorkflowDefinition) -> Graph<'a> {
        let mut incoming: HashMap<&str, Vec<&WorkflowHandoff>> = HashMap::new();
        let mut outgoing: HashMap<&str, Vec<&WorkflowHandoff>> = HashMap::new();
        for edge in &workflow.handoffs {
            incoming.entry(&edge.to).or_default().push(edge);
            outgoing.entry(&edge.from).or_default().push(edge);
        }
        Graph {
            profile,
            registered: occurrences(&profile.checks),
            workflow,
            steps: workflow.steps.iter().map(|step| (step.id.as_str(), step)).collect(),
            entries: workflow.entries.iter().map(|entry| entry.step_id.as_str()).collect(),
            incoming,
            outgoing,
        }
    }

    fn incoming(&self, step: &str) -> &[&'a WorkflowHandoff] {
        self.incoming.get(step).map_or(&[], Vec::as_slice)
    }

    fn outgoing(&self, step: &str) -> &[&'a WorkflowHandoff] {
        self.outgoing.get(step).map_or(&[], Vec::as_slice)
    }
}

/// Every stage of the profile has one entry, at a step of that stage.
fn entries_hold(graph: &Graph) -> bool {
    let (entries, stages) = (&graph.workflow.entries, &graph.profile.stages);
    entries.len() == stages.len()
        && unique(entries.iter().map(|entry| entry.stage))
        && entries.iter().all(|entry| {
            stages.contains(&entry.stage)
                && graph.steps.get(entry.step_id.as_str()).is_some_and(|step| step.stage == entry.stage)
        })
}

/// A handoff joins two steps of one stage and carries what the first one has and the second one takes.
fn handoff_holds(edge: &WorkflowHandoff, graph: &Graph) -> bool {
    let (Some(from), Some(to)) = (graph.steps.get(edge.from.as_str()), graph.steps.get(edge.to.as_str())) else {
        return false;
    };
    from.stage == to.stage
        && unique(&edge.artifacts)
        && edge.artifacts.iter().all(|artifact| from.inputs.contains(artifact) || from.outputs.contains(artifact))
        && includes_all(&edge.artifacts, &to.inputs)
}

/// The workflow declares each reference once, and contexts and rules only of a business model it names.
fn references_hold(workflow: &WorkflowDefinition) -> bool {
    workflow.references.as_ref().is_none_or(|references| {
        unique(&references.context_ids)
            && unique(&references.rule_ids)
            && unique(references.adrs.iter().map(|adr| &adr.path))
            && unique(references.decisions.iter().map(|decision| &decision.id))
            && (references.ontology.is_some()
                || (references.context_ids.is_empty() && references.rule_ids.is_empty()))
    })
}

/// A step keeps its stage's contract and names only what the workflow declares and the profile registers.
fn step_holds(step: &WorkflowStep, graph: &Graph) -> bool {
    let contract = stage_contract(step.stage);
    let once = unique(&step.inputs)
        && unique(&step.outputs)
        && unique(&step.preconditions)
        && unique(&step.stop_rules)
        && unique(&step.context_ids)
        && unique(&step.rule_ids)
        && unique(&step.adr_paths)
        && unique(&step.decision_ids);
    // Only artifacts explicitly handed over survive; a step mints neither canonical input nor what the runner derives of
    // another stage's candidate.
    let outputs =
        step.outputs.iter().all(|artifact| !canonical_input(artifact) && !derived_elsewhere(artifact, step.stage));
    let reached = if graph.entries.contains(step.id.as_str()) {
        let inputs = contract.inputs();
        graph.incoming(&step.id).is_empty()
            && includes_all(&step.inputs, &inputs)
            && includes_all(&inputs, &step.inputs)
    } else {
        !graph.incoming(&step.id).is_empty()
    };
    once && outputs
        && reached
        && graph.profile.stages.contains(&step.stage)
        && includes_all(&step.inputs, &COMMON_INPUTS)
        && includes_all(&step.preconditions, &contract.preconditions())
        && includes_all(&step.stop_rules, &contract.stop_rules())
        && declared(step, graph.workflow)
        && occurrences(&step.required_checks)
            .iter()
            .all(|(check, count)| graph.registered.get(check).is_some_and(|registered| count <= registered))
}

/// Whether the workflow declares every reference of the step.
fn declared(step: &WorkflowStep, workflow: &WorkflowDefinition) -> bool {
    let Some(references) = &workflow.references else {
        return step.context_ids.is_empty()
            && step.rule_ids.is_empty()
            && step.adr_paths.is_empty()
            && step.decision_ids.is_empty();
    };
    includes_all(&references.context_ids, &step.context_ids)
        && includes_all(&references.rule_ids, &step.rule_ids)
        && step.adr_paths.iter().all(|path| references.adrs.iter().any(|adr| adr.path == *path))
        && step.decision_ids.iter().all(|id| references.decisions.iter().any(|decision| decision.id == *id))
}

/// Walks the steps in topological order from the entries, with how many of each registered check every permitted path to a
/// step has passed on its current change. Every terminal step yields its stage's outputs, and one of a change holds every
/// registered check. A step the walk never reaches is on or behind a cycle: it would permit endless iterations, also with
/// an exit.
fn paths_hold(graph: &Graph) -> bool {
    let registered = &graph.registered;
    let mut remaining: HashMap<&str, usize> =
        graph.steps.keys().map(|id| (*id, graph.incoming(id).len())).collect();
    let mut ready: Vec<&WorkflowStep> =
        graph.workflow.steps.iter().filter(|step| graph.entries.contains(step.id.as_str())).collect();
    let mut checked: HashMap<&str, HashMap<CheckIdentity, usize>> = HashMap::new();
    while let Some(step) = ready.pop() {
        let mut passed = if holds_change(&step.outputs) {
            HashMap::new()
        } else {
            carried(registered, graph.incoming(&step.id), &checked)
        };
        if !step.required_checks.is_empty() {
            let available = holds_change(&step.inputs) || holds_change(&step.outputs);
            if step.stage != Stage::Change || !available {
                return false;
            }
            for (check, count) in occurrences(&step.required_checks) {
                *passed.entry(check).or_default() += count;
            }
        }
        let next = graph.outgoing(&step.id);
        if next.is_empty() {
            let yields = stage_contract(step.stage)
                .outputs
                .iter()
                .all(|artifact| step.inputs.iter().chain(&step.outputs).any(|available| available == artifact));
            let holds = step.stage != Stage::Change
                || registered.iter().all(|(check, count)| passed.get(check).is_some_and(|passed| passed >= count));
            if !yields || !holds {
                return false;
            }
        }
        checked.insert(&step.id, passed);
        for edge in next {
            if let (Some(left), Some(to)) = (remaining.get_mut(edge.to.as_str()), graph.steps.get(edge.to.as_str()))
            {
                *left -= 1;
                if *left == 0 {
                    ready.push(to);
                }
            }
        }
    }
    checked.len() == graph.steps.len()
}

/// The registered checks every one of the handoffs carries as passed: the fewest of any, none over one that hands over no
/// change.
fn carried<'a>(
    registered: &HashMap<CheckIdentity<'a>, usize>,
    handoffs: &[&WorkflowHandoff],
    checked: &HashMap<&str, HashMap<CheckIdentity<'a>, usize>>,
) -> HashMap<CheckIdentity<'a>, usize> {
    let over = |edge: &WorkflowHandoff, check: &CheckIdentity<'a>| {
        let passed = checked.get(edge.from.as_str()).filter(|_| holds_change(&edge.artifacts));
        passed.and_then(|passed| passed.get(check)).copied().unwrap_or(0)
    };
    registered
        .iter()
        .map(|(check, count)| {
            let least = handoffs.iter().map(|edge| over(edge, check)).min().unwrap_or(0);
            (*check, least.min(*count))
        })
        .collect()
}

/// A step the workflow offers next, with the handoff that leads to it; an entry has none.
struct Offer<'a> {
    step: &'a WorkflowStep,
    handoff: Option<&'a WorkflowHandoff>,
}

/// The next steps the profile's workflow permits for the stage after the observed prefix of completed steps, in handoff
/// order; none once the observed path has reached a terminal step. Call it before each dispatch.
///
/// The stage must have an entry (`NotReady`). Each observation must be of a step offered next (`Conflict`), name each
/// artifact once (`InvalidInput`), hold the step's inputs and outputs, produce no other stage's candidate, have had every
/// artifact its handoff carries, and carry exactly the step's required checks, all passed, or none when it requires none
/// (`NotReady`). A change path that ends must hold the registered checks on its current change (`NotReady`). The current
/// actor, conditional decision approval, basis, budget and stop admission remain the controller's; an artifact's presence
/// grants no authority.
pub fn workflow_dispatch(
    profile: &WorkflowProfile,
    stage: Stage,
    completed: &[WorkflowObservation],
) -> Result<Vec<WorkflowStep>> {
    let workflow = validate_workflow(profile)?;
    let step = |id: &str| workflow.steps.iter().find(|step| step.id == id);
    let entry = workflow.entries.iter().find(|entry| entry.stage == stage).and_then(|entry| step(&entry.step_id));
    let Some(entry) = entry else { return fail(Code::NotReady) };
    let mut next = vec![Offer { step: entry, handoff: None }];
    let mut previous: Option<&WorkflowObservation> = None;
    let mut passed = PassedChecks::new(&profile.checks);
    for observed in completed {
        let Some(Offer { step: current, handoff }) =
            next.into_iter().find(|offer| offer.step.id == observed.step_id)
        else {
            return fail(Code::Conflict);
        };
        observation_holds(observed, current, stage)?;
        if let (Some(previous), Some(handoff)) = (previous, handoff) {
            let had = |artifact| previous.inputs.contains(artifact) || previous.outputs.contains(artifact);
            ensure(handoff.artifacts.iter().all(had), Code::NotReady)?;
            if !holds_change(&handoff.artifacts) {
                passed.clear();
            }
        }
        if holds_change(&observed.outputs) {
            passed.clear();
        }
        passed.add(&observed.checks);
        next = workflow
            .handoffs
            .iter()
            .filter(|edge| edge.from == current.id)
            .filter_map(|edge| Some(Offer { step: step(&edge.to)?, handoff: Some(edge) }))
            .collect();
        // A bootstrap change (no registered check) completes on its observed path alone.
        if next.is_empty() && stage == Stage::Change {
            ensure(change_checks_held(&profile.checks, &passed.results()), Code::NotReady)?;
        }
        previous = Some(observed);
    }
    Ok(next.into_iter().map(|offer| offer.step.clone()).collect())
}

/// Checks what an observation of the step shows by itself (see [`workflow_dispatch`]).
fn observation_holds(observed: &WorkflowObservation, step: &WorkflowStep, stage: Stage) -> Result<()> {
    ensure(unique(&observed.inputs) && unique(&observed.outputs), Code::InvalidInput)?;
    let artifacts = includes_all(&observed.inputs, &step.inputs) && includes_all(&observed.outputs, &step.outputs);
    let candidates =
        observed.outputs.iter().all(|artifact| candidate_stage(artifact).is_none_or(|owner| owner == stage));
    let checks = if step.required_checks.is_empty() {
        observed.checks.is_empty()
    } else {
        development_checks_passed(&step.required_checks, &observed.checks)
    };
    ensure(artifacts && candidates && checks, Code::NotReady)
}

/// The check results observed on the current change of a path.
struct PassedChecks<'a> {
    registered: HashMap<CheckIdentity<'a>, usize>,
    results: HashMap<CheckIdentity<'a>, Vec<&'a CheckResult>>,
}

impl<'a> PassedChecks<'a> {
    fn new(registered: &'a [DevelopmentCheck]) -> PassedChecks<'a> {
        PassedChecks { registered: occurrences(registered), results: HashMap::new() }
    }

    fn clear(&mut self) {
        self.results.clear();
    }

    /// Adds the results. Only the latest ones of as many occurrences as the profile registers count.
    fn add(&mut self, results: &'a [CheckResult]) {
        for result in results {
            let check = check_identity(&result.name, &result.command);
            let kept = self.results.entry(check).or_default();
            kept.push(result);
            if self.registered.get(&check).is_some_and(|limit| kept.len() > *limit) {
                kept.remove(0);
            }
        }
    }

    fn results(&self) -> Vec<CheckResult> {
        self.results.values().flatten().map(|result| (*result).clone()).collect()
    }
}

/// Accepts `completed` only as an observed path that reached a terminal step of the stage's workflow with its actual checks
/// (see [`workflow_dispatch`]); a valid saved graph alone is insufficient. No observation at all is `NotReady`.
pub fn validate_workflow_execution(
    profile: &WorkflowProfile,
    stage: Stage,
    completed: &[WorkflowObservation],
) -> Result<()> {
    ensure(!completed.is_empty(), Code::NotReady)?;
    ensure(workflow_dispatch(profile, stage, completed)?.is_empty(), Code::NotReady)
}
