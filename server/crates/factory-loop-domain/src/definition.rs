use std::sync::LazyLock;

use cruntime::{FactoryDefinition, PatternSchedule, PatternScheduleUnit};
use cstore::{
    DevelopmentCheck, FactoryGoal, FactoryLoopDefinition, FactoryLoopDefinitionSchedule,
    FactoryLoopDefinitionScheduleUnit, FactorySource, Limits, Nullable, ProfileFactory, ProfileFactoryAgent,
    ProfileFactoryHooks, ProfileFactoryMetrics, Project, Record,
};
use domain::{
    DEFAULT_LIMITS, DEFAULT_TOKEN_LIMIT, FACTORY_HOOK_TIMEOUT_MS, FACTORY_READ_TIMEOUT_MS,
    FACTORY_RETRY_BACKOFF_MS, FACTORY_STALL_MS, FACTORY_TURNS,
};
use factory::{DEFAULT_METRICS, LOOP_PATH, TURN_TIMEOUT_MS};
use jsjson::JsStr;
use rules::improvement::Schedule;
use serde::{Deserialize, Serialize};

/// The factory loop's work instructions where no active definition gives its own body: a strict template over the
/// improvement request, as a definition's body is.
pub const DEFAULT_INSTRUCTIONS: &str = "Improve this project's software factory for the improvement request below.
Change only the factory definition (`MILO.md`), the harness instructions (`AGENTS.md` and the development guide)
and the mechanical checks its registered checks run. Never change product code, tests, check configuration, CI
definitions or `.milo/factory/MILO.md`. When agents ignored a rule a check can verify, add or extend that check
rather than only adding guidance. Keep every change small and tied to its improvement point.

{{ issue.title }}

{{ issue.description }}";

/// The definition Milo writes into a repository that has none ([`LOOP_PATH`]), filled with every key the factory loop
/// takes at its default. A project without an active definition runs on exactly these settings, so committing this file
/// unchanged changes nothing.
pub static DEFAULT_DEFINITION: LazyLock<String> = LazyLock::new(|| {
    format!(
        r#"---
# 팩토리 마일로 루프 정의: 반복된 리뷰 지적으로 이 프로젝트의 팩토리(MILO.md·하네스 지침·검사)를 고칩니다.
# 모든 키가 기본값으로 채워져 있습니다. 바꾼 내용은 관리자가 활성화해야 적용됩니다.
# 패턴 리뷰 주기. 꺼짐이 기본이고, 예: {{ unit: week, weekday: 1, time: "09:00", timezone: Asia/Seoul }}
schedule: null
# 패턴 리뷰와 개선 요청 하나의 한도
limits:
  rounds: {rounds}
  activeMinutes: {active_minutes}
  tokens: {DEFAULT_TOKEN_LIMIT}
# 개선 빌드가 프로덕트 마일로 루프의 등록 검사에 더해 실행할 검사
checks: []
# 기본 긴장 지표: 작업 완료율(끝난 요청 가운데 병합된 비율) ↔ 비용(완료한 요청당 토큰·활성 시간)
metrics:
  goal: {goal}
  tension: {tension}
  window_days: {window_days}
agent:
  max_turns: {turns}
  max_retry_backoff_ms: {retry_backoff_ms}
codex:
  stall_timeout_ms: {stall_ms}
  turn_timeout_ms: {turn_timeout_ms}
  read_timeout_ms: {read_timeout_ms}
hooks:
  timeout_ms: {hook_timeout_ms}
---
{DEFAULT_INSTRUCTIONS}
"#,
        rounds = DEFAULT_LIMITS.rounds,
        active_minutes = DEFAULT_LIMITS.active_ms / 60_000.0,
        goal = DEFAULT_METRICS.goal,
        tension = DEFAULT_METRICS.tension,
        window_days = DEFAULT_METRICS.window_days,
        turns = FACTORY_TURNS.default,
        retry_backoff_ms = FACTORY_RETRY_BACKOFF_MS.default,
        stall_ms = FACTORY_STALL_MS.default,
        turn_timeout_ms = TURN_TIMEOUT_MS.default,
        read_timeout_ms = FACTORY_READ_TIMEOUT_MS.default,
        hook_timeout_ms = FACTORY_HOOK_TIMEOUT_MS.default,
    )
});

/// The adopted settings of the factory loop.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoopSettings {
    /// When the pattern review runs on its own.
    pub schedule: Option<FactoryLoopDefinitionSchedule>,
    /// The allowance of the pattern review and of each improvement request.
    pub limits: Limits,
    /// The checks every improvement build runs besides the product's registered checks.
    pub checks: Vec<DevelopmentCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<ProfileFactoryAgent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks: Option<ProfileFactoryHooks>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Record<String>>,
    /// The tension pair; none means [`DEFAULT_METRICS`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metrics: Option<ProfileFactoryMetrics>,
    /// The work prompt template.
    pub instructions: String,
}

/// The factory loop definition a file yields, before the store gives it its identity, revision and times.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoopCandidate {
    pub name: String,
    #[serde(flatten)]
    pub settings: LoopSettings,
    pub source: FactorySource,
    /// The definition that was active.
    pub parent_id: Option<String>,
}

/// The factory loop settings in effect: the active definition's, or without one those of [`DEFAULT_DEFINITION`].
pub fn loop_settings(active: Option<&FactoryLoopDefinition>) -> LoopSettings {
    static DEFAULTS: LazyLock<LoopSettings> = LazyLock::new(|| {
        let default = profile_domain::parse_definition(&*DEFAULT_DEFINITION, FactoryGoal::Factory);
        let default = default.expect("the default definition is valid");
        let nothing = LoopSettings { limits: DEFAULT_LIMITS, ..LoopSettings::default() };
        settings_over(&nothing, &default.definition, &default.body)
    });
    let Some(active) = active else { return DEFAULTS.clone() };
    let active = jsjson::to_value(active).expect("a record is JSON");
    jsjson::from_value(active).expect("a definition holds the settings' members")
}

/// The definition a file yields over the active one, as for `MILO.md`: a key it leaves out keeps the active value, and a
/// key written empty clears it (no schedule, the default limits, no added check or setting). A file without a body keeps
/// the active instructions. A definition without a name is named after the path and the short commit.
pub fn loop_candidate(
    active: Option<&FactoryLoopDefinition>,
    definition: &FactoryDefinition,
    body: &JsStr,
    source: FactorySource,
) -> LoopCandidate {
    let name = definition.name.get().cloned();
    LoopCandidate {
        name: name.unwrap_or_else(|| format!("{LOOP_PATH} {}", js::prefix_utf16(&source.commit, 7))),
        settings: settings_over(&loop_settings(active), definition, body),
        source,
        parent_id: active.map(|active| active.id.clone()),
    }
}

fn settings_over(inherited: &LoopSettings, definition: &FactoryDefinition, body: &JsStr) -> LoopSettings {
    let inherited_parts = ProfileFactory {
        agent: inherited.agent.clone(),
        hooks: inherited.hooks.clone(),
        metrics: inherited.metrics.clone(),
        tools: inherited.tools.clone(),
        ..ProfileFactory::default()
    };
    let (_, parts) = factory::definition_parts(definition, &inherited_parts);
    LoopSettings {
        schedule: match &definition.schedule {
            Nullable::Absent => inherited.schedule.clone(),
            Nullable::Null => None,
            Nullable::Value(schedule) => Some(stored_schedule(schedule)),
        },
        limits: profile_domain::candidate_limits(&inherited.limits, &definition.limits),
        checks: match &definition.checks {
            Nullable::Absent => inherited.checks.clone(),
            Nullable::Null => Vec::new(),
            Nullable::Value(checks) => checks.iter().map(domain::stored_check).collect(),
        },
        agent: parts.agent,
        hooks: parts.hooks,
        tools: parts.tools,
        metrics: parts.metrics,
        instructions: if body.is_empty() {
            inherited.instructions.clone()
        } else {
            body.well_formed().into_owned()
        },
    }
}

/// Whether two settings are the same adopted settings: the order of their tools does not tell them apart, and absent
/// metrics are the defaults.
pub fn same_settings(a: &LoopSettings, b: &LoopSettings) -> bool {
    let adopted = |settings: &LoopSettings| {
        let mut settings = settings.clone();
        settings.metrics.get_or_insert(DEFAULT_METRICS);
        if let Some(tools) = &mut settings.tools {
            tools.sort_unstable_keys();
        }
        settings
    };
    adopted(a) == adopted(b)
}

/// The schedule the pattern review runs by: the active definition's from its activation, or from its creation when the
/// project records no activation.
pub fn active_schedule(project: &Project, active: Option<&FactoryLoopDefinition>) -> Option<Schedule> {
    let active = active?;
    let pattern = pattern_schedule(active.schedule.as_ref()?);
    let set_at = project.factory_loop_activated_at.get().unwrap_or(&active.created_at);
    Some(Schedule { pattern, set_at: *set_at as i64 })
}

fn pattern_schedule(schedule: &FactoryLoopDefinitionSchedule) -> PatternSchedule {
    PatternSchedule {
        month_day: schedule.month_day.map(|day| day as i64),
        time: schedule.time.clone(),
        timezone: schedule.timezone.clone(),
        unit: match schedule.unit {
            FactoryLoopDefinitionScheduleUnit::Day => PatternScheduleUnit::Day,
            FactoryLoopDefinitionScheduleUnit::Month => PatternScheduleUnit::Month,
            FactoryLoopDefinitionScheduleUnit::Week => PatternScheduleUnit::Week,
        },
        weekday: schedule.weekday.map(|day| day as i64),
    }
}

fn stored_schedule(schedule: &PatternSchedule) -> FactoryLoopDefinitionSchedule {
    FactoryLoopDefinitionSchedule {
        month_day: schedule.month_day.map(|day| day as f64),
        time: schedule.time.clone(),
        timezone: schedule.timezone.clone(),
        unit: match schedule.unit {
            PatternScheduleUnit::Day => FactoryLoopDefinitionScheduleUnit::Day,
            PatternScheduleUnit::Month => FactoryLoopDefinitionScheduleUnit::Month,
            PatternScheduleUnit::Week => FactoryLoopDefinitionScheduleUnit::Week,
        },
        weekday: schedule.weekday.map(|day| day as f64),
    }
}
