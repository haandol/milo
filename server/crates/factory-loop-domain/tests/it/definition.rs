use cstore::{
    FactoryGoal, FactoryLoopDefinition, FactoryLoopDefinitionSchedule, FactoryLoopDefinitionScheduleUnit,
    FactorySource, Nullable, Project, ProjectStatus, Provider, SourceConnection,
};
use domain::DEFAULT_TOKEN_LIMIT;
use factory::LOOP_PATH;
use factory_loop_domain::*;
use jsjson::{JsStr, Object, Value};

use crate::support::*;

/// The least polling interval; the recordings were made when it was 10 seconds.
const POLL_FLOOR: f64 = 60_000.0;

/// The default definition's line of the token limit, which came after the recording.
fn token_line() -> String {
    format!("  tokens: {DEFAULT_TOKEN_LIMIT}\n")
}

fn source(commit: &str) -> FactorySource {
    FactorySource {
        path: LOOP_PATH.to_owned(),
        commit: commit.repeat(40),
        digest: format!("digest-{}", commit.repeat(4)),
        ..FactorySource::default()
    }
}

fn candidate(active: Option<&FactoryLoopDefinition>, text: &str, commit: &str) -> LoopCandidate {
    let parsed = profile_domain::parse_definition(text, FactoryGoal::Factory).expect("a valid definition");
    loop_candidate(active, &parsed.definition, &parsed.body, source(commit))
}

fn recorded_candidate(name: &str) -> &'static Value {
    LOOP.member("candidates").member(name)
}

#[test]
fn every_definition_text_of_these_tests_is_read_as_recorded() {
    for case in cases(&LOOP, "parses") {
        let goal: FactoryGoal = decode(case.member("goal"));
        let parsed = profile_domain::parse_definition(case.member("text").as_js().expect("a text"), goal);
        assert_eq!(Value::from(parsed.is_ok()), *case.member("valid"), "{}", case.to_json());
        if let Ok(parsed) = parsed {
            let recorded = with_raised_polling(case.member("definition"));
            assert_eq!(content(&parsed.definition), content_of(&recorded), "{}", case.to_json());
            assert_eq!(Value::from(parsed.body), *case.member("body"));
        }
    }
}

fn with_raised_polling(definition: &Value) -> Value {
    let definition = definition.as_object().expect("a definition").clone();
    let Some(interval) = definition.member("polling").member("interval_ms").as_number() else {
        return definition.into();
    };
    definition.with("polling", Object::new().with("interval_ms", interval.max(POLL_FLOOR))).into()
}

#[test]
fn the_default_definition_and_instructions_are_the_recorded_ones() {
    assert_eq!(DEFAULT_INSTRUCTIONS, text(LOOP.member("defaultInstructions")));
    // The token limit is filled in after the active time.
    assert!(DEFAULT_DEFINITION.contains(&format!("  activeMinutes: 240\n{}", token_line())));
    assert_eq!(DEFAULT_DEFINITION.replacen(&token_line(), "", 1), text(LOOP.member("defaultDefinition")));
}

#[test]
fn a_project_without_an_active_definition_runs_on_exactly_the_default_definitions_settings() {
    let recorded = content_of(LOOP.member("defaultSettings"));
    assert_eq!(content(&loop_settings(None)), recorded);
    assert_eq!(content(&candidate(None, &DEFAULT_DEFINITION, "a").settings), recorded);
}

#[test]
fn the_settings_of_an_active_definition_are_its_own() {
    let active: FactoryLoopDefinition = decode(recorded_candidate("active"));
    let settings = loop_settings(Some(&active));
    assert_eq!(settings.instructions, active.instructions);
    let mut recorded = recorded_candidate("active").as_object().expect("a definition").clone();
    let settings: Value = jsjson::to_value(&settings).unwrap();
    recorded.retain(|key, _| settings.as_object().is_some_and(|settings| settings.has(key)));
    assert_eq!(content_of(&settings), content_of(&recorded.into()));
}

const WEEKLY: &str = "---
name: Weekly improvement
schedule:
  unit: week
  weekday: 1
  time: '09:00'
  timezone: Asia/Seoul
limits:
  rounds: 6
  activeMinutes: 90
checks:
  - name: guide-lint
    command: [node, scripts/lint-guide.mjs]
codex:
  stall_timeout_ms: 120000
polling:
  interval_ms: 60000
tracker:
  active_states: [Todo]
---
Improve the factory for {{ issue.title }}.
";

#[test]
fn a_definition_becomes_a_candidate_of_its_settings_and_body() {
    let candidate = candidate(None, WEEKLY, "a");
    assert_eq!(content(&candidate), content_of(recorded_candidate("first")));
    assert_eq!(candidate.name, "Weekly improvement");
    assert_eq!(candidate.settings.limits.active_ms, 90.0 * 60_000.0);
    assert_eq!(candidate.settings.instructions, "Improve the factory for {{ issue.title }}.");
    assert_eq!(candidate.parent_id, None);
}

#[test]
fn a_later_definition_inherits_what_it_leaves_out_and_clears_what_it_writes_empty() {
    let active: FactoryLoopDefinition = decode(recorded_candidate("active"));
    let text = "---\nschedule: null\nchecks: []\ncodex:\n  stall_timeout_ms: 180000\n---\n";
    let second = candidate(Some(&active), text, "b");
    assert_eq!(content(&second), content_of(recorded_candidate("second")));
    assert_eq!(second.settings.schedule, None);
    assert!(second.settings.checks.is_empty());
    assert_eq!(second.settings.limits, active.limits);
    assert_eq!(second.settings.instructions, active.instructions);
    assert_eq!(second.parent_id, Some(active.id));
    // A definition without a name is named after the path and the short commit.
    assert_eq!(second.name, format!("{LOOP_PATH} bbbbbbb"));
}

#[test]
fn agent_hooks_tools_and_metrics_merge_key_by_key_and_clear_when_written_empty() {
    let active: FactoryLoopDefinition = decode(recorded_candidate("active"));
    let text = "---\nagent:\n  max_turns: 7\nhooks:\n  before_run: make deps\ntools:\n  node: \"24\"\n  python: \"3.12\"\nmetrics:\n  tension: rounds\n---\nLoop body.\n";
    assert_eq!(content(&candidate(Some(&active), text, "c")), content_of(recorded_candidate("settings")));

    let active: FactoryLoopDefinition = decode(recorded_candidate("settingsActive"));
    let clearing = decode(recorded_candidate("clearing").member("definition"));
    let cleared = loop_candidate(Some(&active), &clearing, JsStr::new(""), source("d"));
    assert_eq!(content(&cleared), content_of(recorded_candidate("cleared")));
}

#[test]
fn a_definition_splits_into_its_operations_and_the_settings_over_the_inherited_ones() {
    let parts = LOOP.member("parts");
    let (definition, _) = recorded_definition(&text(parts.member("text")), FactoryGoal::Product);
    let (operations, settings) = factory::definition_parts(&definition, &decode(parts.member("inherited")));
    assert_eq!(content(&operations), content_of(parts.member("over").member("operations")));
    assert_eq!(content(&settings), content_of(parts.member("over").member("settings")));
    // Limits are keyed by normalized state, the smallest where two name one, in the order of an object's keys.
    assert_eq!(operations.max_concurrent_by_state.keys().collect::<Vec<_>>(), ["2", "10", "review", "todo"]);
    let (_, alone) = factory::definition_parts(&definition, &Default::default());
    assert_eq!(content(&alone), content_of(parts.member("alone").member("settings")));
}

#[test]
fn settings_are_the_same_whatever_the_order_of_their_keys() {
    for case in cases(&LOOP, "same") {
        let (a, b): (LoopSettings, LoopSettings) = (decode(case.member("a")), decode(case.member("b")));
        assert_eq!(Value::from(same_settings(&a, &b)), *case.member("same"), "{}", text(case.member("name")));
    }
}

#[test]
fn the_pattern_review_runs_by_the_active_definitions_schedule_from_its_activation() {
    let schedule = FactoryLoopDefinitionSchedule {
        weekday: Some(1.0),
        time: "09:00".to_owned(),
        timezone: "Asia/Seoul".to_owned(),
        ..FactoryLoopDefinitionSchedule::new(FactoryLoopDefinitionScheduleUnit::Week)
    };
    let active = FactoryLoopDefinition { created_at: 100.0, schedule: Some(schedule), ..Default::default() };
    let mut project = Project::new(SourceConnection::new(Provider::Github), ProjectStatus::Active);
    let schedule = active_schedule(&project, Some(&active)).expect("a schedule");
    assert_eq!(schedule.set_at, 100);
    assert_eq!(schedule.pattern.unit.as_str(), "week");
    assert_eq!(schedule.pattern.weekday, Some(1));
    assert_eq!((schedule.pattern.time.as_str(), schedule.pattern.timezone.as_str()), ("09:00", "Asia/Seoul"));
    project.factory_loop_activated_at = Nullable::Value(250.0);
    assert_eq!(active_schedule(&project, Some(&active)).map(|schedule| schedule.set_at), Some(250));
    assert!(active_schedule(&project, None).is_none());
    assert!(active_schedule(&project, Some(&FactoryLoopDefinition::default())).is_none());
}
