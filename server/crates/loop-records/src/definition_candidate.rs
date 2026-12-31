//! The factory loop definition a file yields, as its record holds it.

use cstore::{
    FactoryLoopDefinition, FactoryLoopDefinitionSchedule, FactorySource, Limits, ProfileFactoryAgent,
    ProfileFactoryHooks, ProfileFactoryMetrics,
};
use domain::DEFAULT_TOKEN_LIMIT;
use factory::Parsed;
use factory_loop_domain::loop_candidate;
use jsjson::{Object, Value, obj};
use records::Entry;

use crate::workflow::check_object;

/// The candidate a file yields over the active definition (see [`loop_candidate`]), its members in the record's order.
/// What the file leaves out is the active definition's own member, exactly as stored.
pub(crate) fn candidate_record(
    active: Option<&Entry<FactoryLoopDefinition>>,
    parsed: &Parsed,
    source: FactorySource,
) -> Object {
    let Parsed { definition, body, .. } = parsed;
    let candidate = loop_candidate(active.map(|active| &active.value), definition, body, source);
    let settings = &candidate.settings;
    let source = &candidate.source;
    let record = obj! {
        "name" => &candidate.name,
        "schedule" => Value::or_null(settings.schedule.as_ref().map(schedule_object)),
        "limits" => limits_object(&settings.limits),
        "checks" => settings.checks.iter().map(check_object).collect::<Value>(),
    };
    let sections = [
        ("agent", settings.agent.as_ref().map(agent_object)),
        ("hooks", settings.hooks.as_ref().map(hooks_object)),
        ("tools", settings.tools.as_ref().map(|tools| tools.iter().collect())),
        ("metrics", settings.metrics.as_ref().map(metrics_object)),
    ];
    let mut record = with_given(record, sections)
        .with("instructions", &settings.instructions)
        .with("source", obj! { "path" => &source.path, "commit" => &source.commit, "digest" => &source.digest })
        .with("parentId", Value::or_null(candidate.parent_id.as_ref()));

    let left_out = [
        ("schedule", definition.schedule.is_absent()),
        ("limits", definition.limits.is_absent()),
        ("checks", definition.checks.is_absent()),
        ("agent", definition.agent.is_absent()),
        ("hooks", definition.hooks.is_absent()),
        ("tools", definition.tools.is_absent()),
        ("metrics", definition.metrics.is_absent()),
        ("instructions", body.is_empty()),
    ];
    for (member, _) in left_out.into_iter().filter(|(_, is_left_out)| *is_left_out) {
        if let Some(kept) = active.and_then(|active| active.object().get(member)) {
            record.set(member, kept);
        }
    }
    record
}

fn schedule_object(schedule: &FactoryLoopDefinitionSchedule) -> Object {
    let when =
        obj! { "unit" => schedule.unit.as_str(), "time" => &schedule.time, "timezone" => &schedule.timezone };
    with_given(when, [("weekday", schedule.weekday), ("monthDay", schedule.month_day)])
}

/// The default token limit is kept as none, whether it was written out or inherited.
fn limits_object(limits: &Limits) -> Object {
    let tokens = limits.tokens.filter(|tokens| *tokens != DEFAULT_TOKEN_LIMIT as f64);
    with_given(obj! { "rounds" => limits.rounds, "activeMs" => limits.active_ms }, [("tokens", tokens)])
}

fn agent_object(agent: &ProfileFactoryAgent) -> Object {
    with_given(Object::new(), [("maxTurns", agent.max_turns), ("retryBackoffMaxMs", agent.retry_backoff_max_ms)])
}

fn hooks_object(hooks: &ProfileFactoryHooks) -> Object {
    let scripts = with_given(
        Object::new(),
        [
            ("afterCreate", hooks.after_create.as_ref()),
            ("beforeRun", hooks.before_run.as_ref()),
            ("afterRun", hooks.after_run.as_ref()),
            ("beforeRemove", hooks.before_remove.as_ref()),
        ],
    );
    with_given(scripts, [("timeoutMs", hooks.timeout_ms)])
}

fn metrics_object(metrics: &ProfileFactoryMetrics) -> Object {
    obj! {
        "goal" => metrics.goal.as_str(),
        "tension" => metrics.tension.as_str(),
        "windowDays" => metrics.window_days,
    }
}

/// The object with those members after its own that have a value.
fn with_given<V: Into<Value>, const N: usize>(object: Object, members: [(&str, Option<V>); N]) -> Object {
    let given = members.into_iter().filter_map(|(name, value)| Some((name, value?)));
    given.fold(object, |object, (name, value)| object.with(name, value))
}
