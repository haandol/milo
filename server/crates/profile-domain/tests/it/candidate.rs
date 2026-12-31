use cruntime::{Check, FactoryDefinition, FactoryDefinitionLimits};
use cstore::{DevelopmentCheck, FactorySource, Limits, Nullable, Profile, ProfileWorkflow, TaskKind};
use domain::{DEFAULT_LIMITS, DEFAULT_TOKEN_LIMIT, FACTORY_PATH, Stage};
use profile_domain::{ProfileCandidate, factory_candidate};

fn check(name: &str, command: &[&str]) -> DevelopmentCheck {
    let command = command.iter().map(|part| part.to_string()).collect();
    DevelopmentCheck { name: name.into(), command, ..Default::default() }
}

fn active() -> Profile {
    Profile {
        id: "active".into(),
        project_id: "p".into(),
        revision: 1.0,
        name: "Orders".into(),
        checks: vec![check("test", &["node", "--test"])],
        required_ci: vec!["test".into()],
        limits: Limits { rounds: 3.0, active_ms: 60_000.0, tokens: None },
        stages: vec![TaskKind::Analysis, TaskKind::Change],
        harness_instructions: "Keep the order lookup contract.".into(),
        compatible: true,
        validated: true,
        ..Default::default()
    }
}

fn source(commit: &str) -> FactorySource {
    FactorySource { path: FACTORY_PATH.into(), commit: commit.into(), digest: "d".into(), content_digest: None }
}

fn candidate(active: &Profile, definition: FactoryDefinition, body: &str) -> ProfileCandidate {
    factory_candidate(active, &definition, body.as_ref(), source(&"a".repeat(40)))
}

fn requiring_ci() -> FactoryDefinition {
    FactoryDefinition { required_ci: vec!["build".to_owned()].into(), ..Default::default() }
}

fn limited(limits: FactoryDefinitionLimits) -> FactoryDefinition {
    FactoryDefinition { limits: limits.into(), ..Default::default() }
}

fn default_workflow(checks: &[DevelopmentCheck]) -> ProfileWorkflow {
    let checks: Vec<Check> = checks.iter().map(domain::registered_check).collect();
    let workflow = domain::default_workflow(&[Stage::Analysis, Stage::Change], &checks);
    jsjson::from_value(jsjson::to_value(&workflow).unwrap()).unwrap()
}

#[test]
fn a_definition_keeps_the_active_profile_for_anything_it_omits() {
    let active = active();
    let candidate = candidate(&active, requiring_ci(), "");
    assert_eq!(candidate.required_ci, ["build"]);
    assert_eq!(candidate.checks, active.checks);
    assert_eq!(candidate.limits, active.limits);
    assert_eq!(candidate.harness_instructions, active.harness_instructions);
    assert_eq!(candidate.parent_id, "active");
    assert_eq!(candidate.source, source(&"a".repeat(40)));
}

#[test]
fn a_limit_left_out_keeps_the_active_one() {
    let definition = limited(FactoryDefinitionLimits { rounds: 8.into(), ..Default::default() });
    let limits = candidate(&active(), definition, "").limits;
    assert_eq!(limits, Limits { rounds: 8.0, active_ms: 60_000.0, tokens: None });
}

#[test]
fn instructions_a_definition_does_not_replace_stay_the_template_or_the_plain_text_they_are() {
    let active = active();
    let templated = Profile {
        harness_instructions: "Work on {{ issue.identifier }}".into(),
        instructions_template: Some(true),
        ..active.clone()
    };
    let kept = candidate(&templated, requiring_ci(), "");
    assert_eq!(kept.harness_instructions, "Work on {{ issue.identifier }}");
    assert!(kept.instructions_template);
    let plain = candidate(&active, requiring_ci(), "");
    assert_eq!(plain.harness_instructions, active.harness_instructions);
    assert!(!plain.instructions_template);
    let replaced = candidate(&active, FactoryDefinition::default(), "Work on {{ issue.title }}");
    assert_eq!(replaced.harness_instructions, "Work on {{ issue.title }}");
    assert!(replaced.instructions_template);
}

#[test]
fn checks_and_external_ci_clear_to_none_and_limits_to_the_product_default() {
    let active = active();
    let cleared = FactoryDefinition { checks: vec![].into(), required_ci: Nullable::Null, ..Default::default() };
    let cleared = jsjson::to_value(&candidate(&active, cleared, "")).unwrap();
    assert_eq!(cleared.member("checks").to_json(), "[]");
    assert_eq!(cleared.member("requiredCi").to_json(), "[]");
    let unlimited = FactoryDefinition { limits: Nullable::Null, ..Default::default() };
    assert_eq!(candidate(&active, unlimited, "").limits, DEFAULT_LIMITS);
    let rounds = limited(FactoryDefinitionLimits { rounds: Nullable::Null, ..Default::default() });
    let expected = Limits { rounds: DEFAULT_LIMITS.rounds, active_ms: 60_000.0, tokens: None };
    assert_eq!(candidate(&active, rounds, "").limits, expected);
}

/// The default token limit is kept as none, written out or cleared, so a definition filled with the defaults is the
/// same as an empty one.
#[test]
fn a_token_limit_is_taken_kept_or_cleared() {
    let mut active = active();
    active.limits.tokens = Some(90_000_000.0);
    let tokens = |tokens: Nullable<i64>| {
        let definition = limited(FactoryDefinitionLimits { tokens, ..Default::default() });
        candidate(&active, definition, "").limits.tokens
    };
    assert_eq!(tokens(5_000_000.into()), Some(5_000_000.0));
    assert_eq!(tokens(Nullable::Absent), Some(90_000_000.0));
    assert_eq!(tokens(Nullable::Null), None);
    assert_eq!(tokens(DEFAULT_TOKEN_LIMIT.into()), None);
}

#[test]
fn a_default_workflow_follows_the_checks_of_the_definition() {
    let mut active = active();
    active.workflow = Some(default_workflow(&active.checks));
    let checks = [check("test", &["node", "--test"]), check("lint", &["node", "--test", "lint.test.js"])];
    let definition = FactoryDefinition {
        checks: checks.iter().map(domain::registered_check).collect::<Vec<_>>().into(),
        ..Default::default()
    };
    assert_eq!(candidate(&active, definition, "Guide A").workflow, Some(default_workflow(&checks)));
}

#[test]
fn a_custom_workflow_stays_when_the_checks_change() {
    let mut active = active();
    let mut custom = default_workflow(&active.checks);
    custom.steps[0].purpose = "Reviewed purpose.".into();
    active.workflow = Some(custom.clone());
    let definition = FactoryDefinition { checks: Nullable::Null, ..Default::default() };
    assert_eq!(candidate(&active, definition, "").workflow, Some(custom));
}

#[test]
fn a_candidate_without_a_name_is_named_after_the_active_one_and_the_commit() {
    let named = |name: &str, commit: &str| {
        let active = Profile { name: name.into(), ..active() };
        factory_candidate(&active, &FactoryDefinition::default(), "Guide".as_ref(), source(commit)).name
    };
    let first = named("기본 프로파일", "0123456789abcdef0123456789abcdef01234567");
    assert_eq!(first, "기본 프로파일 · MILO.md 0123456");
    // A later candidate of that one replaces the suffix instead of stacking it.
    assert_eq!(named(&first, "fedcba9876543210"), "기본 프로파일 · MILO.md fedcba9");
    // The name stays within 200 UTF-16 code units, and no character is split.
    let suffix = " · MILO.md fedcba9";
    let emoji = "😀".repeat(100);
    let bounded = named(&emoji, "fedcba9876543210");
    assert_eq!(bounded, "😀".repeat((200 - suffix.chars().count()) / 2) + suffix);
}
