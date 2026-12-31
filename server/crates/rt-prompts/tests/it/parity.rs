//! Replays the recorded prompts of contract-valid inputs: every line of text exactly, and a line of JSON data as the same
//! value whose objects keep the recorded key order, except those the contract's types write in alphabetical order. The
//! recordings stay as they are; what the instructions have changed since is listed here.

use cruntime::{Record, RuntimeInput, RuntimeWorkInput, WorkflowHandoff};
use domain::{CheckResult, DevelopmentCheck, WorkflowStep};
use jsjson::{Object, Value};
use rt_prompts::{
    Artifact, EvaluationObservation, WorkOptions, WorkflowContext, continuation_prompt, judge_prompt, plan_prompt,
    probe_writer_prompt, review_prompt, work_prompt,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// The review prompt's recorded defect sentence, and the one that replaced it when the review began to title each defect
/// and to mark the pre-existing ones.
const RECORDED_DEFECTS: &str = "Report every defect that needs fixing. ";
const REVIEWED_DEFECTS: &str = "Report every defect that needs fixing, each with a short title. Set preExisting true only for a defect that is already at the fixed base commit and that the change does not add, worsen or newly reach, and quote its code as the head holds it, unchanged from the base; every other defect, one in a behavior marked unexecuted included, has preExisting false. ";

/// The recorded work instructions that changed with the file list, and what replaced them: the runner sets a cited file's
/// digest and expands a directory's coverage entry, a step's artifact that the fixed context holds is not repeated, an
/// ontology is told how its lists follow from its Turtle, an analysis the rules its work scope is judged by, a plan that a
/// registered check runs with the project's dependencies, a build that the runner runs the checks, and a judge that no
/// plan's probe has those dependencies.
const REPLACED_INSTRUCTIONS: &[(&str, &str)] = &[
    (
        "it contains no check output; you may rerun a registered check yourself. Fix",
        "it contains no check output. The runner runs the registered checks again after this turn, so do not run them yourself: every file a command leaves in /workspace counts as your change, one Git ignores included. Fix",
    ),
    (
        "and event-policy handoffs with source/target steps and reaction condition. Rules, steps",
        "and event-policy handoffs with source/target steps and reaction condition. The runner compares these lists with the Turtle and refuses a candidate that differs, so derive them from it: a step's predecessors are exactly the steps whose flowsTo names it, never one linked to it only through an event and its policy; a rule's stepIds are exactly the steps it constrains, those started by a policy it constrains, those that use a concept it constrains and all of a process it constrains, its contextId is the context of one of those steps, and the ruleIds of a step are exactly the rules that reach it so; a handoff is one emitting step, the event, one policy it triggers and one step that policy starts, named and described by the policy's label, definition and reactionCondition, and its contextId is the context of the emitting step, also when the policy belongs to another one. Every event that triggers a policy is emitted by at least one step: an event that comes from outside the repository, such as a webhook or a timer, has a step of stepKind \"outside-system\" that emits it. Rules, steps",
    ),
    (
        "or unknown with reason. Preserve existing",
        "or unknown with reason. A coverage path is a file, or a directory followed by /** for every tracked file under it that no closer entry names: group the files that share a status and a reason, give a file its own entry only when it differs, and never call a group analyzed unless what you read supports it for all of its files. The runner writes the entry of each file and records a file no entry covers as unknown. Preserve existing",
    ),
    (
        "(path/digest/quote)",
        "(path/digest/quote, with digest \"fixed\" for a fixed-source file, which the runner replaces with the file's own)",
    ),
    (
        "Cite literal quotes with the supplied file digests,",
        "Cite literal quotes, with digest \"fixed\" for a fixed-source file, which the runner replaces with the file's own,",
    ),
    ("with literal quotes and the supplied file digests,", "with literal quotes,"),
    (
        "to produce the declared outputs. Handoffs",
        "to produce the declared outputs. An artifact with contextFields instead of a value has those fields of the fixed context below as its value. Handoffs",
    ),
    (
        "Every scenario has an observable expected outcome. Its source",
        "The control service checks workScope mechanically and any gap stops the request, so check these rules yourself before you answer. (1) realizations of a rule, step or handoff cite only decision documents that docs/adr/.mapping.json records as Accepted, each by an exact quote of the contract the element realizes, with unresolvedReason null; code, tests, design documents and guidance belong in evidence, never in realizations. Leave out an element that no Accepted decision states and that the request does not state either: it is an implementation detail, not business meaning. That the repository has no Accepted decision for an element the request states is no question to ask: the element waits for the decision this request leads to. (2) A workUnit's realizations are exactly the realizations of the rules, steps and handoffs it owns, the same path and quote each, no more and no fewer. (3) ruleIds of a step and stepIds of a rule mirror each other; every rule and step is owned by a workUnit of its own context, and both steps of a handoff by units that list that handoff. (4) A workUnit has a precondition for every predecessor of its steps, even one it owns itself, and the unit owning a handoff's toStepId has a precondition with stepId fromStepId and condition copied character for character from the handoff. (5) Every rule and handoff has a scenario, every scenario names at least one rule of the scope in ruleIds, and one that names a handoff also names every ruleId of both of its steps. A condition the request sets on the code itself, such as its structure or its dependencies, is a rule the request states, applied to the step that code serves. (6) No concept is more important than analysis.importance, and importanceEvidence cites fixed-source files only, never requestStatement. (7) affectedPaths and the allowedPaths of the workUnits name the same files; a file of several contexts also needs sharedScope; only a feature or contract_change names files that do not exist yet. (8) Coverage of an area is complete when it has elements and not_applicable when it has none, always with fixed-source evidence. (9) Every quote is an exact, unabridged substring of its file. (10) checkRefs of a scenario names only supplied checks, each by its exact name and at least one when any is supplied, whichever method verifies the scenario; describe a new test or a manual comparison in verification.detail and never give it a name in checkRefs. (11) behavior is changed for a scenario that a discrepancy names and for one on a rule or handoff that only the request states. Behavior the repository already has and the request keeps is preserved: its rule then cites the repository file that shows it, besides the request. State only the rules, steps and handoffs the request changes or must keep; a handoff is an event that passes work to another step's policy, not a call or a prop between components, and a scope without one is normal.\n\nEvery scenario has an observable expected outcome. Its source",
    ),
    (
        "rather than editing existing ones. Do not commit",
        "rather than editing those of the fixed base. Do not commit",
    ),
    (
        "or modify policy/credentials. If implementation needs",
        "or modify policy/credentials. Do not run builds, tests, type checks, linters, generators or package installation in /workspace yourself, even when the repository's own guidance asks for it: the runner runs the registered checks after your turn and gives you what failed to fix, and every file a command leaves in /workspace counts as your change, one Git ignores included, so build output or a rewritten cache gets the whole round refused. If implementation needs",
    ),
    (
        "instead of reporting it in scenarioProblems. ",
        "instead of reporting it in scenarioProblems. The build's registered checks and the tests it adds run separately, in a workspace the hooks prepared with the project's dependencies, so a scenario verified by one of them is executable even when no test can run it without them. Then let testMethod drive what a program without installed dependencies can observe of the outcome, through a module of plain functions the interface provides where the outcome allows one; when nothing of it can be observed that way, say so in testMethod and name the check that covers it: the scenario goes on without this evidence and people review it. ",
    ),
    (
        "When an approved scenario cannot be executed as approved, or would have to change, report it",
        "When neither its fixed verification nor any test can execute an approved scenario as approved, or it would have to change, report it",
    ),
    (
        "at least one scenario is not proven. ",
        "at least one scenario is not proven. Under every plan the probes run without network or installed dependencies, so no plan can execute a scenario that only a test needing the project's packages, such as a mounted component or page, can prove: it is one no plan could execute. The registered checks, which passed before this evaluation, run such tests apart from it and are not among the observations; never ask for their results. ",
    ),
];

/// The end of what a build is told that goes on from an earlier one, and what it is told since unless it may change nothing.
/// Every recorded one has a plan.
const CONTINUED: &str = "Continue from it; do not start over.";
const EARLIER_TESTS: &str = "\n\nA test file that an earlier build of this request added is part of your change: correct or remove what no longer holds in it, so that no test contradicts the implementation.";

/// A prompt recorded for a fixed input.
#[derive(Deserialize)]
struct Case {
    name: String,
    call: String,
    input: Value,
    #[serde(default)]
    options: Options,
    prompt: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Options {
    workflow: Option<Workflow>,
    verified_checks: Option<Vec<DevelopmentCheck>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Workflow {
    step: WorkflowStep,
    artifacts: Vec<Artifact>,
    handoffs: Vec<WorkflowHandoff>,
    read_only: bool,
}

#[test]
fn prompts_match_the_recorded_prompts() {
    let cases: Vec<Case> = jsjson::decode(include_bytes!("../../testdata/typescript-prompts.json")).unwrap();
    assert!(!cases.is_empty());
    for case in &cases {
        let (got, want) = (build(case), expected(case));
        let (got, want): (Vec<&str>, Vec<&str>) = (got.split('\n').collect(), want.split('\n').collect());
        assert_eq!(got.len(), want.len(), "{}: the number of lines", case.name);
        for (number, (got, want)) in got.iter().zip(want).enumerate() {
            let place = format!("{}, line {}", case.name, number + 1);
            if want.starts_with('{') {
                assert_same_data(&place, &jsjson::parse(got).unwrap(), &jsjson::parse(want).unwrap());
            } else {
                assert_eq!(*got, want, "{place}");
            }
        }
    }
}

fn build(case: &Case) -> String {
    let raw = case.input.to_json();
    let member = |name: &str| case.input.member(name).clone();
    let work = || cruntime::decode::<RuntimeWorkInput>(raw.as_bytes()).expect("a valid work input");
    let prompt = match case.call.as_str() {
        "work" => work_prompt_of(&work(), &case.options),
        "plan" => plan_prompt(&work()),
        "probeWriter" => {
            let tools: Option<Record<String>> = read(member("languageTools"));
            probe_writer_prompt(&read(member("plan")), tools.as_ref(), None)
        }
        "judge" => {
            let observations: Vec<EvaluationObservation> = read(member("observations"));
            judge_prompt(&read(member("plan")), &observations)
        }
        "continuation" => {
            let checks: Vec<CheckResult> = read(member("checks"));
            continuation_prompt(read(member("turn")), &checks, &[])
        }
        "review" => {
            review_prompt(&cruntime::decode::<RuntimeInput>(raw.as_bytes()).expect("a valid runtime input"))
        }
        call => panic!("unknown call {call:?}"),
    };
    prompt.unwrap()
}

fn work_prompt_of(input: &RuntimeWorkInput, options: &Options) -> base::Result<String> {
    let workflow = options.workflow.as_ref().map(|workflow| WorkflowContext {
        step: &workflow.step,
        artifacts: &workflow.artifacts,
        handoffs: &workflow.handoffs,
        read_only: workflow.read_only,
    });
    work_prompt(input, &WorkOptions { workflow, verified_checks: options.verified_checks.as_deref() })
}

fn read<T: DeserializeOwned>(value: Value) -> T {
    jsjson::from_value(value).unwrap()
}

/// The recorded prompt with what has changed since.
fn expected(case: &Case) -> String {
    let (call, prompt) = (case.call.as_str(), case.prompt.clone());
    if call == "review" {
        assert!(prompt.contains(RECORDED_DEFECTS));
        return prompt.replacen(RECORDED_DEFECTS, REVIEWED_DEFECTS, 1);
    }
    if !["work", "plan", "judge", "continuation"].contains(&call) {
        return prompt;
    }
    let prompt = REPLACED_INSTRUCTIONS.iter().fold(prompt, |prompt, (old, new)| prompt.replacen(old, new, 1));
    let is_read_only = case.options.workflow.as_ref().is_some_and(|workflow| workflow.read_only);
    let prompt =
        if is_read_only { prompt } else { prompt.replacen(CONTINUED, &format!("{CONTINUED}{EARLIER_TESTS}"), 1) };
    match prompt.rsplit_once('\n') {
        Some((before, context)) if call == "work" => format!("{before}\n{}", with_listed_files(context)),
        _ => prompt,
    }
}

/// A recorded fixed context with its file list as a prompt gives it now: the recording gave each file's digest, kind and
/// reason. What it lists is still the recorded files, in their order.
fn with_listed_files(context: &str) -> String {
    let recorded = jsjson::parse(context).unwrap();
    let mut listed = Object::new();
    for (name, value) in recorded.as_object().unwrap().iter() {
        if name != "files" {
            listed.set(name, value);
            continue;
        }
        let files = value.as_array().unwrap();
        assert!(!files.is_empty());
        let paths: Vec<&Value> = files.iter().map(|file| file.member("path")).collect();
        let is_text = |file: &Value| file.member("kind").as_js().is_some_and(|kind| kind == "text");
        let exceptions = files.iter().filter(|file| !is_text(file) || !file.member("reason").is_nullish());
        let notes: Vec<Object> = exceptions
            .map(|file| {
                let reason = Some(file.member("reason")).filter(|reason| !reason.is_undefined());
                Object::new()
                    .with("path", file.member("path"))
                    .with("kind", file.member("kind"))
                    .with("reason", Value::or_null(reason))
            })
            .collect();
        listed.set("files", paths);
        listed.set("fileNotes", notes);
    }
    jsjson::stringify(&listed.into()).unwrap()
}

fn assert_same_data(path: &str, got: &Value, want: &Value) {
    match (got, want) {
        (Value::Object(got), Value::Object(want)) => {
            let names = |object: &Object| object.keys().map(ToOwned::to_owned).collect::<Vec<_>>();
            let (got_names, want_names) = (names(got), names(want));
            let mut sorted = want_names.clone();
            sorted.sort();
            assert!(
                got_names == want_names || got_names == sorted,
                "{path}: keys {got_names:?}, want {want_names:?}"
            );
            for (name, member) in got.iter() {
                assert_same_data(&format!("{path}.{name}"), member, want.get(name).unwrap());
            }
        }
        (Value::Array(got), Value::Array(want)) => {
            assert_eq!(got.len(), want.len(), "{path}: the number of items");
            for (index, (got, want)) in got.iter().zip(want).enumerate() {
                assert_same_data(&format!("{path}[{index}]"), got, want);
            }
        }
        _ => assert_eq!(got, want, "{path}"),
    }
}
