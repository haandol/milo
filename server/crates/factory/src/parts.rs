use cruntime::{
    FactoryDefinition, FactoryDefinitionMetrics, FactoryDefinitionMetricsGoal, FactoryDefinitionMetricsTension,
    FactoryDefinitionTracker, FactoryDefinitionTrackerStates,
};
use cstore::{
    FactoryOperations, Goal, Nullable, ProfileFactory, ProfileFactoryAgent, ProfileFactoryHooks,
    ProfileFactoryLanding, ProfileFactoryMetrics, ProfileFactoryPreview, ProfileFactoryTracker,
    ProfileFactoryTrackerStates, Record, Tension,
};
use jsjson::{JsStr, Object, Value};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::settings::DEFAULT_METRICS;

/// Splits a valid definition into the operational settings, which apply without an administrator's adoption, and the
/// settings that need it: the definition's over `inherited`, the active profile's.
///
/// A key the definition leaves out keeps the inherited value, at every level; a key written empty clears it, and a section
/// left without a value goes. A preview left incomplete stays so, for the validation of the candidate to name what is
/// missing. The language tools and the UI test are one value each, which replaces the inherited one whole.
pub fn definition_parts(
    definition: &FactoryDefinition,
    inherited: &ProfileFactory,
) -> (FactoryOperations, ProfileFactory) {
    let settings = ProfileFactory {
        agent: section(&definition.agent, &inherited.agent, |agent, from: ProfileFactoryAgent| {
            ProfileFactoryAgent {
                max_turns: over(&agent.max_turns, from.max_turns, number),
                retry_backoff_max_ms: over(&agent.max_retry_backoff_ms, from.retry_backoff_max_ms, number),
            }
        }),
        hooks: section(&definition.hooks, &inherited.hooks, |hooks, from: ProfileFactoryHooks| {
            ProfileFactoryHooks {
                after_create: over(&hooks.after_create, from.after_create, String::clone),
                after_run: over(&hooks.after_run, from.after_run, String::clone),
                before_remove: over(&hooks.before_remove, from.before_remove, String::clone),
                before_run: over(&hooks.before_run, from.before_run, String::clone),
                timeout_ms: over(&hooks.timeout_ms, from.timeout_ms, number),
            }
        }),
        landing: section(&definition.landing, &inherited.landing, |landing, from: ProfileFactoryLanding| {
            ProfileFactoryLanding {
                ci_retries: over(&landing.ci_retries, from.ci_retries, number),
                enabled: over(&landing.enabled, from.enabled, bool::clone),
            }
        }),
        metrics: over(&definition.metrics, inherited.metrics.clone(), |metrics| {
            metrics_over(metrics, inherited.metrics.as_ref())
        }),
        preview: section(&definition.preview, &inherited.preview, |preview, from: ProfileFactoryPreview| {
            ProfileFactoryPreview {
                command: over(&preview.command, Some(from.command), Vec::clone).unwrap_or_default(),
                port: over(&preview.port, Some(from.port), number).unwrap_or_default(),
                ready_seconds: over(&preview.ready_seconds, from.ready_seconds, number),
                routes: over(&preview.routes, Some(from.routes), Vec::clone).unwrap_or_default(),
            }
        }),
        tools: over(&definition.tools, inherited.tools.clone(), Record::clone),
        tracker: section(&definition.tracker, &inherited.tracker, tracker_over),
        ui_test: over(&definition.ui_test, inherited.ui_test.clone(), recast),
    };
    (operations(definition), settings)
}

/// A setting over an inherited one: left out it inherits, null clears, anything else replaces.
fn over<T, U>(value: &Nullable<T>, inherited: Option<U>, convert: impl FnOnce(&T) -> U) -> Option<U> {
    match value {
        Nullable::Absent => inherited,
        Nullable::Null => None,
        Nullable::Value(value) => Some(convert(value)),
    }
}

/// A section over an inherited one, merged key by key; it goes when nothing is left of it.
fn section<D, S: Clone + Default + PartialEq>(
    value: &Nullable<D>,
    inherited: &Option<S>,
    merge: impl FnOnce(&D, S) -> S,
) -> Option<S> {
    let merged = over(value, inherited.clone(), |section| merge(section, inherited.clone().unwrap_or_default()));
    if value.is_value() { merged.filter(|merged| *merged != S::default()) } else { merged }
}

fn number(value: &i64) -> f64 {
    *value as f64
}

/// A value in the type another contract gives the same data.
fn recast<T: Serialize, U: DeserializeOwned>(value: &T) -> U {
    let value = jsjson::to_value(value).expect("a contract value is JSON");
    jsjson::from_value(value).expect("the contracts share the type")
}

fn tracker_over(tracker: &FactoryDefinitionTracker, from: ProfileFactoryTracker) -> ProfileFactoryTracker {
    let states_over =
        |states: &FactoryDefinitionTrackerStates, from: ProfileFactoryTrackerStates| ProfileFactoryTrackerStates {
            done: over(&states.done, from.done, String::clone),
            review: over(&states.review, from.review, String::clone),
            started: over(&states.started, from.started, String::clone),
            ticket_reviewed: over(&states.ticket_reviewed, from.ticket_reviewed, String::clone),
        };
    ProfileFactoryTracker {
        active_states: over(&tracker.active_states, from.active_states, Vec::clone),
        required_labels: over(&tracker.required_labels, from.required_labels, Vec::clone),
        states: section(&tracker.states, &from.states, states_over),
        terminal_states: over(&tracker.terminal_states, from.terminal_states, Vec::clone),
        write_back: over(&tracker.write_back, from.write_back, bool::clone),
    }
}

/// The metrics of a definition, where what is cleared or never set is the default.
fn metrics_over(metrics: &FactoryDefinitionMetrics, from: Option<&ProfileFactoryMetrics>) -> ProfileFactoryMetrics {
    let goal = |goal: &FactoryDefinitionMetricsGoal| match goal {
        FactoryDefinitionMetricsGoal::CiFirstPass => Goal::CiFirstPass,
        FactoryDefinitionMetricsGoal::CompletionRate => Goal::CompletionRate,
    };
    let tension = |tension: &FactoryDefinitionMetricsTension| match tension {
        FactoryDefinitionMetricsTension::Cost => Tension::Cost,
        FactoryDefinitionMetricsTension::Rounds => Tension::Rounds,
    };
    ProfileFactoryMetrics {
        goal: over(&metrics.goal, from.map(|from| from.goal), goal).unwrap_or(DEFAULT_METRICS.goal),
        tension: over(&metrics.tension, from.map(|from| from.tension), tension).unwrap_or(DEFAULT_METRICS.tension),
        window_days: over(&metrics.window_days, from.map(|from| from.window_days), number)
            .unwrap_or(DEFAULT_METRICS.window_days),
    }
}

fn operations(definition: &FactoryDefinition) -> FactoryOperations {
    let agent = definition.agent.get().cloned().unwrap_or_default();
    let codex = definition.codex.get().cloned().unwrap_or_default();
    let polling = definition.polling.get().cloned().unwrap_or_default();
    let number = |value: Nullable<i64>| value.into_option().map(|value| value as f64);
    FactoryOperations {
        max_concurrent: number(agent.max_concurrent_agents),
        max_concurrent_by_state: limits_by_state(
            agent.max_concurrent_agents_by_state.into_option().unwrap_or_default(),
        ),
        poll_interval_ms: number(polling.interval_ms),
        read_timeout_ms: number(codex.read_timeout_ms),
        stall_ms: number(codex.stall_timeout_ms),
        turn_timeout_ms: number(codex.turn_timeout_ms),
    }
}

/// The concurrency limits keyed by normalized ticket state, the lower of two whose states normalize alike.
///
/// Two states are names of members every JavaScript object has, and are read as such: `__proto__` holds no limit, and the
/// limit of `constructor` is no number.
fn limits_by_state(limits: Record<i64>) -> Record<f64> {
    let mut by_state = Object::new();
    for (state, &limit) in limits.iter() {
        let state = domain::normalize_name(state);
        let limit = match by_state.number(&state) {
            Some(earlier) => js::min(earlier, limit as f64),
            None if state == "__proto__" => continue,
            None if state == "constructor" => f64::NAN,
            None => limit as f64,
        };
        by_state.set(state, limit);
    }
    let entry = |(state, limit): (&JsStr, &Value)| {
        (state.well_formed().into_owned(), limit.as_number().unwrap_or(f64::NAN))
    };
    by_state.iter().map(entry).collect()
}
