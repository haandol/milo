use cruntime::{Check, FactoryDefinition, FactoryDefinitionAgent, Nullable, PatternSchedule, PatternScheduleUnit};
use cstore::{
    FactoryAdjustment, FactoryGoal, FactoryOperations, Goal, ProfileFactory, ProfileFactoryAgent,
    ProfileFactoryHooks, ProfileFactoryMetrics, ProfileFactoryTracker, Record, Tension,
};
use factory::{
    EffectiveOperations, PROBLEM_MAPPING, PROBLEM_UNCLOSED, PROBLEM_YAML, PROBLEMS_MAX, definition_parts,
    effective_operations, stall_limit_ms,
};

use crate::{parsed, parsed_for, refused, refused_for};

const DEFINITION: &str = "---
name: Orders factory
checks:
  - name: unit
    command: [node, --test]
requiredCi: [build]
limits:
  rounds: 8
  activeMinutes: 90
tracker:
  states:
    review: In Review
landing:
  ciRetries: 1
preview:
  command: [node, preview.mjs]
  port: 4173
  routes: [/, /orders]
---
Keep the order lookup authorization contract.
";

const SYMPHONY: &str = r#"---
tracker:
  kind: linear
  endpoint: https://api.linear.app/graphql
  api_key: $LINEAR_API_KEY
  project_slug: orders
  active_states: [Todo, In Progress]
  terminal_states: [Done, Cancelled]
  required_labels: [Agent]
polling:
  interval_ms: 90000
workspace:
  root: ~/work
agent:
  max_concurrent_agents: 4
  max_concurrent_agents_by_state: { "In Progress": 2 }
  max_turns: 12
  max_retry_backoff_ms: 120000
codex:
  command: codex app-server
  approval_policy: never
  stall_timeout_ms: 600000
  turn_timeout_ms: 900000
  read_timeout_ms: 8000
hooks:
  after_create: bun install --frozen-lockfile
  before_run: git status
  timeout_ms: 120000
server:
  port: 4000
---
Work on {{ issue.identifier }}: {{ issue.title }}{% if attempt %} (attempt {{ attempt }}){% endif %}
"#;

/// A definition of this front matter and no body.
fn front(settings: &str) -> String {
    format!("---\n{settings}\n---\n")
}

fn texts(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|text| (*text).to_owned()).collect()
}

fn check(name: &str, command: &str) -> Check {
    Check { command: texts(&[command]), kind: None, name: name.into(), timeout_ms: None }
}

fn adjustment(key: &str, value: f64) -> FactoryAdjustment {
    FactoryAdjustment { key: key.into(), value }
}

fn tools(tools: &[(&str, &str)]) -> Record<String> {
    tools.iter().map(|(name, version)| (*name, (*version).to_owned())).collect()
}

fn settings_of(text: &str) -> ProfileFactory {
    definition_parts(&parsed(text).definition, &ProfileFactory::default()).1
}

fn operations_of(text: &str) -> FactoryOperations {
    definition_parts(&parsed(text).definition, &ProfileFactory::default()).0
}

#[track_caller]
fn assert_names(text: &str, problem: &str) {
    let problems = refused(text).join(" ");
    assert!(problems.contains(problem), "{problems} do not name {problem}");
}

#[test]
fn front_matter_holds_the_settings_and_the_rest_is_the_body() {
    let parsed_definition = parsed(DEFINITION);
    let definition = &parsed_definition.definition;
    assert_eq!(definition.name, Nullable::Value("Orders factory".into()));
    let unit = Check { command: texts(&["node", "--test"]), ..check("unit", "") };
    assert_eq!(definition.checks, Nullable::Value(vec![unit]));
    let limits = definition.limits.get().expect("limits");
    assert_eq!((&limits.rounds, &limits.active_minutes), (&Nullable::Value(8), &Nullable::Value(90)));
    let states = definition.tracker.get().and_then(|tracker| tracker.states.get()).expect("states of the tracker");
    assert_eq!(states.review, Nullable::Value("In Review".into()));
    let preview = definition.preview.get().expect("a preview");
    assert_eq!(
        (&preview.port, &preview.routes),
        (&Nullable::Value(4173), &Nullable::Value(texts(&["/", "/orders"])))
    );
    assert_eq!(parsed_definition.body, "Keep the order lookup authorization contract.");
}

#[test]
fn a_text_without_front_matter_is_all_body() {
    let parsed = parsed("Only guidance.");
    assert_eq!(parsed.definition, FactoryDefinition::default());
    assert_eq!(parsed.body, "Only guidance.");
    assert!(parsed.ignored.is_empty() && parsed.adjusted.is_empty());
}

#[test]
fn front_matter_of_white_space_alone_sets_nothing() {
    for front_matter in ["", " ", "\t", "\u{A0}", "\n\u{2028}\n"] {
        assert_eq!(parsed(&front(front_matter)).definition, FactoryDefinition::default(), "{front_matter:?}");
    }
}

#[test]
fn a_refused_definition_has_a_problem_that_names_the_setting() {
    let many_tools: Vec<_> = (0..11).map(|index| format!("  tool{index}: '1.0'")).collect();
    for (settings, problem) in [
        ("checks: [", "YAML"),
        ("- a", "맵"),
        ("limits:\n  rounds: 1000\n  activeMinutes: 10", "limits.rounds"),
        ("limits:\n  rounds: 3\n  activeMinutes: 9999", "activeMinutes"),
        ("limits:\n  tokens: 200000001", "limits.tokens"),
        ("limits:\n  tokens: 0", "limits.tokens"),
        // An alias of a node that holds a scalar.
        ("a: &x [1]\nname: *x", "YAML"),
        ("preview:\n  command: [x]\n  port: 4000\n  routes: [orders]", "routes"),
        ("preview:\n  command: [x]\n  port: 4000\n  routes: [/, /a, /b, /c, /d, /e]", "routes"),
        // A tool of a backend, a repository, an address or a path.
        ("tools:\n  'asdf:python': '3.13'", "tools.asdf:python"),
        ("tools:\n  'ubi:cli/cli': '2.0'", "tools.ubi:cli/cli"),
        ("tools:\n  'https://example.com/plugin.git': '1.0'", "tools.https://example.com/plugin.git"),
        ("tools:\n  './tools/python': '3.13'", "tools../tools/python"),
        ("tools:\n  python: latest", "tools.python"),
        ("tools:\n  python: ''", "tools.python"),
        ("tools:\n  python: 'path:/opt/python'", "tools.python"),
        // A version that YAML reads as a number.
        ("tools:\n  python: 3.10", "tools.python"),
        (&format!("tools:\n{}", many_tools.join("\n")), "tools"),
    ] {
        assert_names(&front(settings), problem);
    }
    assert_names("---\nname: x\n", "닫히지");
}

#[test]
fn a_preview_names_up_to_five_routes() {
    let text = front("preview:\n  command: [x]\n  port: 4000\n  routes: [/, /a, /b, /c, /d]");
    let definition = parsed(&text).definition;
    let preview = definition.preview.get().expect("a preview");
    assert_eq!(preview.routes, Nullable::Value(texts(&["/", "/a", "/b", "/c", "/d"])));
}

#[test]
fn language_tools_are_one_value_that_replaces_keeps_or_clears_the_inherited_one() {
    let definition = parsed(&front("tools:\n  python: '3.13'\n  java: temurin-21")).definition;
    let declared = tools(&[("python", "3.13"), ("java", "temurin-21")]);
    assert_eq!(definition.tools, Nullable::Value(declared.clone()));
    // Tools are no operational setting: they travel with the adopted profile only.
    let (operations, settings) = definition_parts(&definition, &ProfileFactory::default());
    assert_eq!(operations, FactoryOperations::default());
    assert_eq!(settings, ProfileFactory { tools: Some(declared.clone()), ..ProfileFactory::default() });
    let inherited =
        ProfileFactory { tools: Some(tools(&[("python", "3.12"), ("go", "1.23")])), ..ProfileFactory::default() };
    // A tool that the declared map leaves out is not installed.
    assert_eq!(definition_parts(&definition, &inherited).1.tools, Some(declared));
    assert_eq!(definition_parts(&FactoryDefinition::default(), &inherited).1, inherited);
    let cleared = parsed(&front("tools: {}")).definition;
    assert_eq!(definition_parts(&cleared, &inherited).1, ProfileFactory::default());
}

#[test]
fn the_keys_of_symphony_are_taken_or_ignored_and_split_into_operations_and_settings() {
    let parsed = parsed(SYMPHONY);
    let ignored = [
        "tracker.kind",
        "tracker.endpoint",
        "tracker.api_key",
        "tracker.project_slug",
        "workspace",
        "codex.command",
        "codex.approval_policy",
        "server",
    ];
    assert_eq!(parsed.ignored, ignored);
    let (operations, settings) = definition_parts(&parsed.definition, &ProfileFactory::default());
    assert_eq!(
        operations,
        FactoryOperations {
            max_concurrent: Some(4.0),
            max_concurrent_by_state: [("in progress", 2.0)].into_iter().collect(),
            poll_interval_ms: Some(90_000.0),
            read_timeout_ms: Some(8_000.0),
            stall_ms: Some(600_000.0),
            turn_timeout_ms: Some(900_000.0),
        }
    );
    assert_eq!(
        settings,
        ProfileFactory {
            agent: Some(ProfileFactoryAgent { max_turns: Some(12.0), retry_backoff_max_ms: Some(120_000.0) }),
            hooks: Some(ProfileFactoryHooks {
                after_create: Some("bun install --frozen-lockfile".into()),
                before_run: Some("git status".into()),
                timeout_ms: Some(120_000.0),
                ..ProfileFactoryHooks::default()
            }),
            tracker: Some(ProfileFactoryTracker {
                active_states: Some(texts(&["Todo", "In Progress"])),
                required_labels: Some(texts(&["Agent"])),
                terminal_states: Some(texts(&["Done", "Cancelled"])),
                ..ProfileFactoryTracker::default()
            }),
            ..ProfileFactory::default()
        }
    );
}

#[test]
fn effective_operations_are_capped_by_the_installation_and_use_the_stricter_limit_of_silence() {
    assert_eq!(
        effective_operations(Some(&operations_of(SYMPHONY)), 3.0),
        EffectiveOperations {
            poll_interval_ms: 90_000.0,
            max_concurrent: 3.0,
            max_concurrent_by_state: [("in progress", 2.0)].into_iter().collect(),
            stall_ms: 600_000.0,
            read_timeout_ms: 8_000.0,
        }
    );
    assert_eq!(
        effective_operations(None, 10.0),
        EffectiveOperations {
            poll_interval_ms: 60_000.0,
            max_concurrent: 10.0,
            max_concurrent_by_state: Record::new(),
            stall_ms: 300_000.0,
            read_timeout_ms: 5_000.0,
        }
    );
}

#[test]
fn what_symphony_refuses_is_refused() {
    let many_names: Vec<_> = (0..101).map(|index| format!("c{index}")).collect();
    for (settings, problem) in [
        ("agent:\n  max_turns: 0", "agent.max_turns"),
        ("hooks:\n  timeout_ms: -1", "hooks.timeout_ms"),
        ("polling:\n  interval_ms: 0", "polling.interval_ms"),
        ("agent:\n  max_concurrent_agents: 0", "agent.max_concurrent_agents"),
        ("agent:\n  max_turns: 2.5", "agent.max_turns"),
        ("codex:\n  stall_timeout_ms: 90000.5", "codex.stall_timeout_ms"),
        ("polling:\n  interval_ms: soon", "polling.interval_ms"),
        ("polling:\n  interval_ms: \"15s\"", "polling.interval_ms"),
        ("agent:\n  max_concurrent_agents_by_state: 3", "agent.max_concurrent_agents_by_state"),
        ("tracker:\n  active_states: \" , \"", "tracker.active_states"),
        // A list of Milo's own past its bound.
        (&format!("requiredCi: [{}]", many_names.join(", ")), "requiredCi"),
    ] {
        assert_names(&front(settings), problem);
    }
    for (body, problem) in [
        ("{{ issue.title | shout }}", "템플릿"),
        ("{{ issue.unknown_field }}", "정의되지 않은 변수"),
        // A property of a field that is null now, and one of the attempt.
        ("Fix {{ issue.branch_name.unknown_field }}", "정의되지 않은 변수"),
        ("Work{{ attempt.unknown_field }}.", "정의되지 않은 변수"),
        ("{% include 'secrets' %}", "템플릿"),
    ] {
        assert_names(body, problem);
    }
}

#[test]
fn unknown_keys_have_no_effect_at_any_level_and_are_named() {
    let parsed_definition = parsed(&front(
        "merge: always\nagent:\n  max_tokens: 5\n  max_turns: 7\nlimits:\n  round: 3\nx_extension:\n  a: 1",
    ));
    assert_eq!(parsed_definition.ignored, ["merge", "agent.max_tokens", "limits.round", "x_extension"]);
    let agent = FactoryDefinitionAgent { max_turns: Nullable::Value(7), ..FactoryDefinitionAgent::default() };
    let expected = FactoryDefinition { agent: Nullable::Value(agent), ..FactoryDefinition::default() };
    assert_eq!(parsed_definition.definition, expected);
    // A section that held only unknown keys inherits as an absent one does, instead of clearing.
    let only_unknown = parsed(&front("agent:\n  max_tokens: 5")).definition;
    assert_eq!(only_unknown, FactoryDefinition::default());
    let agent = ProfileFactoryAgent { max_turns: Some(9.0), retry_backoff_max_ms: Some(60_000.0) };
    let inherited = ProfileFactory { agent: Some(agent), ..ProfileFactory::default() };
    assert_eq!(definition_parts(&only_unknown, &inherited).1, inherited);
}

#[test]
fn at_most_fifty_ignored_keys_are_named_and_each_is_cut() {
    let long = "가".repeat(300);
    let keys: Vec<_> = std::iter::once(long.clone()).chain((0..60).map(|index| format!("x{index}"))).collect();
    let settings: Vec<_> = keys.iter().map(|key| format!("{key}: 1")).collect();
    let ignored = parsed(&front(&settings.join("\n"))).ignored;
    assert_eq!(ignored.len(), 50);
    assert_eq!(ignored[0], long[..200 * "가".len()]);
    assert_eq!(ignored[49], "x48");
}

#[test]
fn a_check_with_an_unknown_key_is_kept() {
    let parsed = parsed(&front("checks:\n  - name: unit\n    command: [x]\n    retry: 2"));
    assert_eq!(parsed.ignored, ["checks.0.retry"]);
    assert_eq!(parsed.definition.checks, Nullable::Value(vec![check("unit", "x")]));
}

#[test]
fn a_check_has_the_kind_it_declares_or_none() {
    let declared: String = domain::CHECK_KINDS
        .iter()
        .map(|kind| format!("  - name: {kind}\n    command: [x]\n    kind: {kind}\n", kind = kind.as_str()))
        .collect();
    let parsed = parsed(&front(&format!("checks:\n{declared}  - name: plain\n    command: [y]")));
    assert!(parsed.ignored.is_empty());
    let checks = parsed.definition.checks.into_option().expect("checks");
    let kinds: Vec<_> = checks.iter().map(|check| check.kind.map(|kind| kind.as_str())).collect();
    let expected = ["type", "lint", "test", "architecture", "build", "other"];
    assert_eq!(kinds, expected.map(Some).into_iter().chain([None]).collect::<Vec<_>>());
}

#[test]
fn a_check_whose_kind_milo_does_not_know_is_kept_without_a_kind() {
    let parsed_definition = parsed(&front(concat!(
        "checks:\n  - name: unit\n    command: [x]\n    kind: unit-test\n",
        "  - name: lint\n    command: [y]\n    kind: 3\n",
        "  - name: vet\n    command: [z]\n    kind: lint",
    )));
    assert_eq!(parsed_definition.ignored, ["checks.0.kind", "checks.1.kind"]);
    let vet = Check { kind: Some(cruntime::CheckKind::Lint), ..check("vet", "z") };
    assert_eq!(
        parsed_definition.definition.checks,
        Nullable::Value(vec![check("unit", "x"), check("lint", "y"), vet])
    );
    let loop_text = front("checks:\n  - name: unit\n    command: [x]\n    kind: tests");
    assert_eq!(parsed_for(FactoryGoal::Factory, &loop_text).ignored, ["checks.0.kind"]);
}

#[test]
fn the_time_limit_of_a_check_is_taken_within_its_bounds_and_refused_outside_them() {
    let limited = |limit: &str| front(&format!("checks:\n  - name: e2e\n    command: [x]\n    timeoutMs: {limit}"));
    for (text, limit) in [("1000", 1_000), ("300000", 300_000), ("3600000", 3_600_000)] {
        let expected = Check { timeout_ms: Some(limit), ..check("e2e", "x") };
        assert_eq!(parsed(&limited(text)).definition.checks, Nullable::Value(vec![expected]));
    }
    // A key of Milo's own is never moved to a bound.
    for text in ["0", "999", "3600001", "7200000", "1500.5", "'300000'"] {
        assert_names(&limited(text), "checks.0.timeoutMs");
    }
}

#[test]
fn a_number_past_the_safe_integers_is_moved_to_the_upper_bound() {
    for (settings, key, bound) in [
        ("agent:\n  max_turns: 100000000000000000000", "agent.max_turns", 50.0),
        ("polling:\n  interval_ms: '9999999999999999'", "polling.interval_ms", 600_000.0),
        (
            "agent:\n  max_concurrent_agents_by_state:\n    Todo: 100000000000000000000",
            "agent.max_concurrent_agents_by_state.Todo",
            50.0,
        ),
    ] {
        assert_eq!(parsed(&front(settings)).adjusted, [adjustment(key, bound)]);
    }
}

#[test]
fn numbers_of_symphony_outside_the_range_are_moved_to_the_nearest_bound_and_named() {
    let text = front(concat!(
        "polling:\n  interval_ms: 1000\n",
        "agent:\n  max_concurrent_agents: 500\n  max_turns: '80'\n  max_retry_backoff_ms: 99999999\n",
        "codex:\n  stall_timeout_ms: 1\n  turn_timeout_ms: 99999999\n  read_timeout_ms: 10\n",
        "hooks:\n  timeout_ms: 99999999",
    ));
    let parsed_definition = parsed(&text);
    assert!(parsed_definition.ignored.is_empty());
    let expected = [
        adjustment("polling.interval_ms", 60_000.0),
        adjustment("agent.max_concurrent_agents", 50.0),
        adjustment("agent.max_turns", 50.0),
        adjustment("agent.max_retry_backoff_ms", 3_600_000.0),
        adjustment("codex.stall_timeout_ms", 60_000.0),
        adjustment("codex.turn_timeout_ms", 3_600_000.0),
        adjustment("codex.read_timeout_ms", 1_000.0),
        adjustment("hooks.timeout_ms", 600_000.0),
    ];
    assert_eq!(parsed_definition.adjusted, expected);
    let operations = operations_of(&text);
    assert_eq!(
        operations,
        FactoryOperations {
            max_concurrent: Some(50.0),
            max_concurrent_by_state: Record::new(),
            poll_interval_ms: Some(60_000.0),
            read_timeout_ms: Some(1_000.0),
            stall_ms: Some(60_000.0),
            turn_timeout_ms: Some(3_600_000.0),
        }
    );
    let settings = ProfileFactory {
        agent: Some(ProfileFactoryAgent { max_turns: Some(50.0), retry_backoff_max_ms: Some(3_600_000.0) }),
        hooks: Some(ProfileFactoryHooks { timeout_ms: Some(600_000.0), ..ProfileFactoryHooks::default() }),
        ..ProfileFactory::default()
    };
    assert_eq!(settings_of(&text), settings);
    assert!(parsed(&front("polling:\n  interval_ms: 120000")).adjusted.is_empty());
}

#[test]
fn a_limit_by_state_that_symphony_ignores_is_ignored_and_the_others_are_kept() {
    let text = front(concat!(
        "agent:\n  max_concurrent_agents_by_state:\n",
        "    Todo: 0\n    Review: many\n    \"  \": 2\n    In Progress: 2\n    Merging: 99",
    ));
    let parsed_definition = parsed(&text);
    let ignored = ["Todo", "Review", "  "].map(|state| format!("agent.max_concurrent_agents_by_state.{state}"));
    assert_eq!(parsed_definition.ignored, ignored);
    assert_eq!(parsed_definition.adjusted, [adjustment("agent.max_concurrent_agents_by_state.Merging", 50.0)]);
    let expected = [("in progress", 2.0), ("merging", 50.0)].into_iter().collect();
    assert_eq!(operations_of(&text).max_concurrent_by_state, expected);
    // Without a valid limit the installation's hold.
    let none = parsed(&front("agent:\n  max_concurrent_agents_by_state:\n    Todo: -1")).definition;
    assert_eq!(none, FactoryDefinition::default());
}

#[test]
fn a_stall_time_of_zero_or_less_turns_the_judgement_of_quiet_time_off() {
    for stall in ["0", "-1", "'-5'"] {
        let text = front(&format!("codex:\n  stall_timeout_ms: {stall}\n  turn_timeout_ms: 600000"));
        assert!(parsed(&text).adjusted.is_empty(), "{stall}");
        let operations = operations_of(&text);
        assert_eq!(operations.stall_ms, Some(0.0), "{stall}");
        assert_eq!(effective_operations(Some(&operations), 10.0).stall_ms, 0.0, "{stall}");
    }
}

#[test]
fn a_blank_required_label_is_kept_since_no_ticket_carries_it() {
    for labels in ["[agent, ' ']", "'agent, '"] {
        let tracker = settings_of(&front(&format!("tracker:\n  required_labels: {labels}"))).tracker;
        assert_eq!(tracker.and_then(|tracker| tracker.required_labels), Some(texts(&["agent", ""])), "{labels}");
    }
    refused(&front("tracker:\n  required_labels: ' , '"));
}

#[test]
fn the_same_format_is_read_for_both_goals_and_each_ignores_the_keys_of_the_other() {
    let text = concat!(
        "---\nname: Weekly improvement\n",
        "schedule:\n  unit: week\n  weekday: 1\n  time: '09:00'\n  timezone: Asia/Seoul\n",
        "limits:\n  rounds: 6\n  activeMinutes: 90\n",
        "checks:\n  - name: guide-lint\n    command: [node, scripts/lint-guide.mjs]\n",
        "codex:\n  stall_timeout_ms: 120000\n",
        "polling:\n  interval_ms: 60000\ntracker:\n  active_states: [Todo]\n---\n",
        "Improve the factory for {{ issue.title }}.\n",
    );
    let improvement = parsed_for(FactoryGoal::Factory, text);
    let schedule = PatternSchedule {
        month_day: None,
        time: "09:00".into(),
        timezone: "Asia/Seoul".into(),
        unit: PatternScheduleUnit::Week,
        weekday: Some(1),
    };
    assert_eq!(improvement.definition.schedule, Nullable::Value(schedule));
    assert_eq!(improvement.definition.limits.get().map(|limits| &limits.rounds), Some(&Nullable::Value(6)));
    assert!(improvement.definition.polling.is_absent());
    assert_eq!(improvement.ignored, ["tracker", "polling"]);
    let product = parsed(text);
    assert_eq!(
        product.definition.polling.get().map(|polling| &polling.interval_ms),
        Some(&Nullable::Value(60_000))
    );
    assert_eq!(product.ignored, ["schedule"]);
    refused_for(FactoryGoal::Factory, &front("schedule:\n  unit: week\n  time: 9am"));
}

#[test]
fn metrics_that_are_left_out_are_the_defaults() {
    let metrics = settings_of(&front("metrics:\n  tension: rounds\n  window_days: 14")).metrics;
    let expected =
        ProfileFactoryMetrics { goal: Goal::CompletionRate, tension: Tension::Rounds, window_days: 14.0 };
    assert_eq!(metrics, Some(expected));
}

#[test]
fn metrics_are_measured_over_one_to_ninety_days() {
    let over = |days: i64| front(&format!("metrics:\n  window_days: {days}"));
    for days in [1, 90] {
        parsed_for(FactoryGoal::Factory, &over(days));
    }
    for days in [0, 91] {
        refused_for(FactoryGoal::Factory, &over(days));
    }
}

#[test]
fn a_workflow_file_as_written_for_symphony_is_read() {
    let text = concat!(
        "---\ntracker:\n  kind: linear\n  endpoint: https://api.linear.app/graphql\n  api_key: $LINEAR_API_KEY\n",
        "  project_slug: orders\n  active_states: Todo, In Progress\n  terminal_states: [Done, Cancelled]\n",
        "polling:\n  interval_ms: \"90000\"\nworkspace:\n  root: ~/symphony_workspaces\n",
        "hooks:\n  after_create: |\n    git clone git@github.com:team/orders.git .\n",
        "agent:\n  max_concurrent_agents: 10\n  max_turns: 20\ncodex:\n  command: codex app-server\n---\n",
        "You are working on {{ issue.identifier }}: {{ issue.title }}\n",
    );
    let parsed = parsed(text);
    let ignored = [
        "tracker.kind",
        "tracker.endpoint",
        "tracker.api_key",
        "tracker.project_slug",
        "workspace",
        "codex.command",
    ];
    assert_eq!(parsed.ignored, ignored);
    let definition = parsed.definition;
    let tracker = definition.tracker.get().expect("a tracker");
    assert_eq!(tracker.active_states, Nullable::Value(texts(&["Todo", "In Progress"])));
    let hooks = definition.hooks.get().expect("hooks");
    assert_eq!(hooks.after_create, Nullable::Value("git clone git@github.com:team/orders.git .\n".into()));
    assert_eq!(definition.polling.get().map(|polling| &polling.interval_ms), Some(&Nullable::Value(90_000)));
}

#[test]
fn every_key_of_symphonys_specification_is_taken_or_named_as_ignored() {
    let read = |key: &str, value: &str| {
        let (section, child) = key.split_once('.').expect("a key of a section");
        parsed(&format!("---\n{section}:\n  {child}: {value}\n---\nWork on {{{{ issue.identifier }}}}.\n"))
    };
    for (key, value) in [
        ("tracker.kind", r#""linear""#),
        ("tracker.provider", r#"{"project_slug":"orders","api_key":"$LINEAR_API_KEY"}"#),
        ("workspace.root", r#""~/symphony_workspaces""#),
        ("codex.command", r#""codex app-server""#),
        ("codex.approval_policy", r#""never""#),
        ("codex.thread_sandbox", r#""workspace-write""#),
        ("codex.turn_sandbox_policy", r#"{"type":"workspaceWrite"}"#),
    ] {
        let parsed = read(key, value);
        let named = if key == "workspace.root" { "workspace" } else { key };
        assert_eq!(parsed.ignored, [named]);
        assert_eq!(parsed.definition, FactoryDefinition::default(), "{key}");
    }
    for (key, value) in [
        ("tracker.required_labels", r#"["milo"]"#),
        ("tracker.active_states", r#"["Todo","In Progress"]"#),
        ("tracker.terminal_states", r#"["Done","Cancelled"]"#),
        ("polling.interval_ms", "90000"),
        ("hooks.after_create", r#""git clone git@github.com:team/orders.git .""#),
        ("hooks.before_run", r#""npm ci""#),
        ("hooks.after_run", r#""echo done""#),
        ("hooks.before_remove", r#""echo bye""#),
        ("hooks.timeout_ms", "60000"),
        ("agent.max_concurrent_agents", "4"),
        ("agent.max_turns", "10"),
        ("agent.max_retry_backoff_ms", "300000"),
        ("agent.max_concurrent_agents_by_state", r#"{"todo":2}"#),
        ("codex.turn_timeout_ms", "3600000"),
        ("codex.read_timeout_ms", "5000"),
        ("codex.stall_timeout_ms", "300000"),
    ] {
        let parsed = read(key, value);
        assert!(parsed.ignored.is_empty(), "{key}");
        assert_ne!(parsed.definition, FactoryDefinition::default(), "{key}");
    }
}

#[test]
fn the_problems_a_file_alone_decides_are_found_for_both_goals() {
    let template_problem = liquid::template_problem("{{ secret_thing }}").expect("a problem");
    for goal in [FactoryGoal::Product, FactoryGoal::Factory] {
        for (text, problem) in [
            ("---\npolling: {}\n", PROBLEM_UNCLOSED),
            ("---\nlimits: [1\n---\n", PROBLEM_YAML),
            ("---\n- one\n---\n", PROBLEM_MAPPING),
            (
                "---\nlimits:\n  rounds: many\n---\n",
                "limits.rounds: Invalid input: expected number, received string",
            ),
            ("Work on {{ secret_thing }}.\n", template_problem),
        ] {
            assert_eq!(refused_for(goal, text), [problem]);
        }
    }
    let valid = concat!(
        "---\npolling:\n  interval_ms: 5\nunknown_key: 1\nchecks:\n  - name: unit\n    command: [node, --test]\n---\n",
        "Work on {{ issue.title }}.\n",
    );
    assert_eq!(parsed(valid).ignored, ["unknown_key"]);
    assert_eq!(parsed_for(FactoryGoal::Factory, valid).ignored, ["polling", "unknown_key"]);
}

#[test]
fn at_most_twenty_problems_are_reported_in_the_order_of_the_schema() {
    let numbers: Vec<_> = (0..30).map(|number| number.to_string()).collect();
    let problems = refused(&front(&format!("requiredCi: [{}]\nlimits: {{rounds: 0}}", numbers.join(", "))));
    assert_eq!(problems.len(), PROBLEMS_MAX);
    assert_eq!(problems[0], "requiredCi.0: Invalid input: expected string, received number");
}

#[test]
fn a_body_is_taken_up_to_its_bound() {
    parsed(&"a".repeat(100_000));
    assert_eq!(refused(&"a".repeat(100_001)), ["본문은 100000자를 넘을 수 없습니다."]);
    // The bound counts UTF-16 code units.
    parsed(&"😀".repeat(50_000));
    refused(&("😀".repeat(50_000) + "a"));
}

#[test]
fn nesting_is_read_to_a_thousand_levels() {
    let nested = |levels: usize| front(&format!("x_deep: {}{}", "[".repeat(levels), "]".repeat(levels)));
    parsed(&nested(999));
    assert_eq!(refused(&nested(1001)), [PROBLEM_YAML]);
    assert_eq!(refused(&nested(100_000)), [PROBLEM_YAML]);
}

#[test]
fn nested_aliases_without_a_scalar_are_read_and_not_expanded() {
    // Twelve levels of ten aliases each: 10^12 parts when it is written out.
    let mut text = "x:\n  - &a0 []\n".to_owned();
    for level in 1..=12 {
        let aliases = [&*format!("*a{}", level - 1); 10].join(", ");
        text.push_str(&format!("  - &a{level} [{aliases}]\n"));
    }
    assert_eq!(parsed(&front(&text)).ignored, ["x"]);
    // At a key that is known the value is judged where the schema looks, no deeper.
    let problems = refused(&front(&text.replace("x:", "requiredCi:")));
    assert_eq!(problems[0], "requiredCi.0: Invalid input: expected string, received array");
}

#[test]
fn a_stall_limit_is_the_default_where_the_judgement_is_off() {
    for (stall, limit) in
        [(None, 300_000.0), (Some(0.0), 300_000.0), (Some(-5.0), 300_000.0), (Some(90_000.0), 90_000.0)]
    {
        assert_eq!(stall_limit_ms(stall), limit, "{stall:?}");
    }
}

#[test]
fn a_polling_interval_applied_under_earlier_bounds_is_read_within_the_current_ones() {
    for (stored, read) in [(10_000.0, 60_000.0), (30_000.0, 60_000.0), (90_000.0, 90_000.0), (900_000.0, 600_000.0)]
    {
        let operations = FactoryOperations { poll_interval_ms: Some(stored), ..FactoryOperations::default() };
        assert_eq!(effective_operations(Some(&operations), 10.0).poll_interval_ms, read, "{stored}");
    }
}

#[test]
fn a_token_limit_is_read_up_to_the_capacity_of_the_service() {
    let definition = parsed(&front("limits:\n  tokens: 200000000")).definition;
    assert_eq!(definition.limits.get().map(|limits| &limits.tokens), Some(&Nullable::Value(200_000_000)));
}
