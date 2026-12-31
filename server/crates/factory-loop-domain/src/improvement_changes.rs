use std::collections::HashSet;
use std::sync::LazyLock;

use cruntime::{FactoryDefinition, FactoryDefinitionAgent, RuntimeSnapshot};
use cstore::{DevelopmentCheck, FactoryGoal, FileChange, Nullable, ProfileFactory};
use domain::FACTORY_PATH;
use factory::{LOOP_PATH, Parsed};
use jsjson::JsStr;
use serde::Serialize;

/// What a batch's changes come to, judged against its base.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImprovementChanges {
    /// What the changes alter that an improvement must not, one problem each.
    pub violations: Vec<String>,
    pub enforcement: ChangeEnforcement,
}

/// What a batch's changes enforce mechanically, by the names of registered checks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeEnforcement {
    /// The checks the changed definition registers that neither the active profile nor the base definition has.
    pub added: Vec<String>,
    /// The checks the profile or the base already had whose mechanical check files the changes alter.
    pub harness: Vec<String>,
}

impl ChangeEnforcement {
    /// Every check the changes enforce: the added ones, then the harness checks.
    pub fn checks(&self) -> Vec<String> {
        [self.added.as_slice(), &self.harness].concat()
    }
}

/// What a whole batch weakens.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Weakening {
    /// Keeps the batch from activation.
    pub weakening: Vec<String>,
    /// Keeps the batch a draft for a person to judge.
    pub unconfirmed: Vec<String>,
}

/// What a batch's changes alter that an improvement must not, and what they enforce, judged only from the files they
/// change. `checks` are the registered checks of the active profile.
///
/// An improvement may change only the factory definition, the harness instructions (`AGENTS.md`, the development guide)
/// and the mechanical checks. Product code, tests, check configuration, a CI definition, the factory loop definition and
/// every other file are outside it. Within the definition it may change the prompt template, the registered checks and
/// the hooks, and must leave the limits, the required external CI, the operational settings, the agent limits and every
/// other setting. A branch without a definition reads as the empty definition.
pub fn improvement_changes(
    base: &RuntimeSnapshot,
    changes: &[FileChange],
    checks: &[DevelopmentCheck],
) -> ImprovementChanges {
    let batch = Batch::read(base, changes, checks);
    ImprovementChanges { violations: batch.violations(), enforcement: batch.enforcement() }
}

/// What the whole batch weakens, from its changes against the base, judged on the scope [`improvement_changes`] allows.
///
/// A weakening is a change of a file outside that scope (also of one only a check the batch registered names), a removed
/// harness instruction file, or a removed file a registered check runs. Left to a person are removed lines of harness
/// instructions or of the definition's prompt template, and a changed file a registered check runs. A file the base lacks
/// weakens nothing.
pub fn batch_weakening(base: &RuntimeSnapshot, changes: &[FileChange], checks: &[DevelopmentCheck]) -> Weakening {
    let batch = Batch::read(base, changes, checks);
    let mut result = Weakening::default();
    for change in changes {
        let path = change.path.as_str();
        if !batch.is_in_scope(path) {
            result.weakening.push(format!("개선이 바꿀 수 없는 파일 변경: {path}"));
            continue;
        }
        let Some(before) = content_at(base, path) else { continue };
        let is_guidance = path == FACTORY_PATH || is_harness_instruction(path);
        match change.content.as_deref() {
            None if is_guidance => result.weakening.push(format!("하네스 지침 파일 삭제: {path}")),
            None => result.weakening.push(format!("등록 검사가 실행하는 파일 삭제: {path}")),
            Some(after) if is_guidance => {
                if removes_line(&guidance(path, before), &guidance(path, after)) {
                    result.unconfirmed.push(format!("지침 문장을 지웠습니다: {path}"));
                }
            }
            Some(after) if after != before => {
                result.unconfirmed.push(format!("등록 검사가 실행하는 파일을 바꿨습니다: {path}"));
            }
            Some(_) => {}
        }
    }
    result
}

/// A batch's changes against its base, with the definitions of both read.
struct Batch<'a> {
    changes: &'a [FileChange],
    /// The checks that exist without the batch: the active profile's, then the base definition's.
    existing_checks: Vec<Check>,
    before: Definition,
    /// The definition the changes write; none when they leave it as it is.
    after: Option<Definition>,
    /// The mechanical check files the changes may alter.
    mechanical: HashSet<String>,
}

/// A definition read with the product goal, or why it is none.
type Definition = Result<Parsed, Vec<String>>;

/// A registered check, of a profile or of a definition.
struct Check {
    name: String,
    command: Vec<String>,
}

impl<'a> Batch<'a> {
    fn read(base: &RuntimeSnapshot, changes: &'a [FileChange], checks: &[DevelopmentCheck]) -> Batch<'a> {
        let before = read_definition(content_at(base, FACTORY_PATH));
        let change = changes.iter().find(|change| change.path == FACTORY_PATH);
        let after = change.map(|change| read_definition(change.content.as_deref()));
        let profile_checks =
            checks.iter().map(|check| Check { name: check.name.clone(), command: check.command.clone() });
        let existing_checks: Vec<Check> = profile_checks.chain(checks_of(&before)).collect();
        let mechanical = mechanical_files(base, &existing_checks, after.as_ref());
        Batch { changes, existing_checks, before, after, mechanical }
    }

    /// Whether an improvement may change `path` at all.
    fn is_in_scope(&self, path: &str) -> bool {
        path == FACTORY_PATH || is_harness_instruction(path) || self.mechanical.contains(path)
    }

    /// In the order of the changes and then of the definition's settings.
    fn violations(&self) -> Vec<String> {
        let mut problems: Vec<String> =
            self.changes.iter().filter_map(|change| self.path_violation(&change.path)).collect();
        match (&self.before, &self.after) {
            (_, Some(Err(_))) => problems.push(format!("{FACTORY_PATH}이 올바른 팩토리 정의가 아닙니다.")),
            (Ok(before), Some(Ok(after))) => {
                problems.extend(setting_violations(&before.definition, &after.definition));
            }
            _ => {}
        }
        problems
    }

    fn path_violation(&self, path: &str) -> Option<String> {
        if domain::is_ci_pipeline_path(path) {
            Some(format!("외부 CI 정의를 바꿀 수 없습니다: {path}"))
        } else if path == LOOP_PATH {
            // Never an improvement's to change, also when a check names it.
            Some(format!("팩토리 마일로 루프 정의를 바꿀 수 없습니다: {path}"))
        } else if !self.is_in_scope(path) {
            Some(format!("팩토리 정의·하네스 지침·등록 검사가 실행하는 파일만 바꿀 수 있습니다: {path}"))
        } else {
            None
        }
    }

    /// A file a check runs that the changes remove enforces nothing.
    fn enforcement(&self) -> ChangeEnforcement {
        let mut result = ChangeEnforcement::default();
        for check in self.after.iter().flat_map(checks_of) {
            let exists = self.existing_checks.iter().any(|existing| existing.name == check.name);
            if !exists && !result.added.contains(&check.name) {
                result.added.push(check.name);
            }
        }
        for check in &self.existing_checks {
            if !result.harness.contains(&check.name) && self.changes_file_of(check) {
                result.harness.push(check.name.clone());
            }
        }
        result
    }

    /// Whether the changes write a mechanical check file that `check` runs.
    fn changes_file_of(&self, check: &Check) -> bool {
        let written =
            self.changes.iter().filter(|change| change.content.is_some()).map(|change| change.path.as_str());
        written
            .filter(|path| {
                self.mechanical.contains(*path) && *path != FACTORY_PATH && !is_harness_instruction(path)
            })
            .any(|path| check_files(&check.command).any(|file| file == path))
    }
}

/// The definition of a text; a missing one is the empty definition.
fn read_definition(text: Option<&str>) -> Definition {
    profile_domain::parse_definition(text.unwrap_or_default(), FactoryGoal::Product)
}

/// The checks a definition registers; none when it is not valid.
fn checks_of(definition: &Definition) -> impl Iterator<Item = Check> {
    let checks = definition.as_ref().ok().and_then(|parsed| parsed.definition.checks.get());
    checks.into_iter().flatten().map(|check| Check { name: check.name.clone(), command: check.command.clone() })
}

/// The files a batch may alter as mechanical checks: those an existing check runs, and those a check of the changed
/// definition runs that the base does not have yet, which are new check scripts. A check the change registers itself
/// never brings a file the base already has into scope, so product code stays out however the change names it; and tests
/// and check configuration (package scripts, build, test-runner and lint settings) are never mechanical checks.
fn mechanical_files(base: &RuntimeSnapshot, existing: &[Check], after: Option<&Definition>) -> HashSet<String> {
    let registered: Vec<Check> = after.into_iter().flat_map(checks_of).collect();
    let new_files =
        registered.iter().flat_map(|check| check_files(&check.command)).filter(|path| !has_file(base, path));
    existing
        .iter()
        .flat_map(|check| check_files(&check.command))
        .chain(new_files)
        .filter(|path| !domain::is_check_configuration_path(path))
        .map(str::to_owned)
        .collect()
}

/// The repository files a registered check runs: the path arguments of its command, without a leading `./`, outside the
/// tests.
fn check_files(command: &[String]) -> impl Iterator<Item = &str> {
    command
        .iter()
        .skip(1)
        .map(|argument| argument.strip_prefix("./").unwrap_or(argument))
        .filter(|path| path.contains(['/', '.']) && !path.starts_with('-') && !domain::is_test_path(path))
}

/// Whether `path` is one of the repository's harness instructions an improvement may change.
fn is_harness_instruction(path: &str) -> bool {
    static PATH: LazyLock<js::Regexp> =
        LazyLock::new(|| js::Regexp::new(r"^(?:.+\/)?AGENTS\.md$|^docs\/development\.md$", ""));
    PATH.test(path)
}

fn has_file(base: &RuntimeSnapshot, path: &str) -> bool {
    base.files.iter().any(|file| file.path == path)
}

fn content_at<'a>(base: &'a RuntimeSnapshot, path: &str) -> Option<&'a str> {
    base.files.iter().find(|file| file.path == path)?.content.as_deref()
}

/// What a change of the definition's settings alters that an improvement must leave. A setting left out inherits and one
/// written empty clears, so the two differ.
fn setting_violations(before: &FactoryDefinition, after: &FactoryDefinition) -> Vec<String> {
    let sections = [
        (before.limits != after.limits, "실행 한도를 바꿀 수 없습니다."),
        (before.required_ci != after.required_ci, "필수 외부 CI를 바꿀 수 없습니다."),
        (operations(before) != operations(after), "동시 실행과 운영 설정을 바꿀 수 없습니다."),
        (agent_limits(before) != agent_limits(after), "에이전트 한도를 바꿀 수 없습니다."),
    ];
    let others = [
        (before.name != after.name, "name"),
        (before.tracker != after.tracker, "tracker"),
        (before.landing != after.landing, "landing"),
        (before.preview != after.preview, "preview"),
        (before.ui_test != after.ui_test, "uiTest"),
        (before.tools != after.tools, "tools"),
        (before.metrics != after.metrics, "metrics"),
        (before.schedule != after.schedule, "schedule"),
    ];
    let sections = sections.into_iter().filter(|(changed, _)| *changed).map(|(_, problem)| problem.to_owned());
    let others = others.into_iter().filter(|(changed, _)| *changed);
    sections
        .chain(others.map(|(_, name)| format!("{FACTORY_PATH}의 {name} 설정은 개선이 바꿀 수 없습니다.")))
        .collect()
}

/// The operational settings (concurrency, state limits, time limits) as their record holds them, where a number that is
/// none reads as null and so equals itself.
fn operations(definition: &FactoryDefinition) -> String {
    let (operations, _) = factory::definition_parts(definition, &ProfileFactory::default());
    jsjson::encode(&operations).expect("a contract value is JSON")
}

/// The turn and retry limits; none when the definition clears them all. The section's other keys are operational
/// settings.
fn agent_limits(definition: &FactoryDefinition) -> Option<(Nullable<i64>, Nullable<i64>)> {
    match &definition.agent {
        Nullable::Absent => Some((Nullable::Absent, Nullable::Absent)),
        Nullable::Null => None,
        Nullable::Value(FactoryDefinitionAgent { max_turns, max_retry_backoff_ms, .. }) => {
            Some((*max_turns, *max_retry_backoff_ms))
        }
    }
}

/// The instructions a file at `path` gives: the prompt template of a valid definition, otherwise the whole text.
fn guidance(path: &str, text: &str) -> String {
    let parsed = (path == FACTORY_PATH).then(|| read_definition(Some(text)));
    match parsed {
        Some(Ok(parsed)) => parsed.body.into_lossy(),
        _ => text.to_owned(),
    }
}

/// Whether `after` lacks a line of `before`. Blank lines and the space around a line do not count.
fn removes_line(before: &str, after: &str) -> bool {
    let kept: HashSet<&JsStr> = lines(after).collect();
    lines(before).any(|line| !kept.contains(line))
}

fn lines(text: &str) -> impl Iterator<Item = &JsStr> {
    text.split('\n').map(|line| JsStr::new(line).trim()).filter(|line| !line.is_empty())
}
