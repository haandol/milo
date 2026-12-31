use std::sync::LazyLock;

use cruntime::{FactoryDefinition, FactoryDefinitionLimits};
use cstore::{
    DevelopmentCheck, FactorySource, Limits, Nullable, Profile, ProfileFactory, ProfileWorkflow, TaskKind,
};
use domain::{DEFAULT_LIMITS, DEFAULT_TOKEN_LIMIT, FACTORY_PATH, Stage};
use jsjson::JsStr;
use regex::Regex;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// The longest name of a profile candidate, in UTF-16 code units.
const NAME_MAX: usize = 200;

/// The profile a definition yields, before the store gives it its identity, revision, times and validation.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileCandidate {
    pub name: String,
    pub checks: Vec<DevelopmentCheck>,
    pub required_ci: Vec<String>,
    pub limits: Limits,
    pub stages: Vec<TaskKind>,
    pub harness_instructions: String,
    pub instructions_template: bool,
    pub extensions: Vec<String>,
    pub parent_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<ProfileWorkflow>,
    pub source: FactorySource,
    pub factory: ProfileFactory,
}

/// The candidate a definition yields: its settings over the active profile's.
///
/// A key the definition leaves out keeps the active value; a key written empty clears it (no checks or external CI, the
/// default limits). A definition without a body keeps the active instructions as they are, template or plain text; a
/// body is a template. A workflow that is the default one for the active checks follows the new checks; a reviewed
/// custom workflow stays. The factory settings are merged by [`factory::definition_parts`].
pub fn factory_candidate(
    active: &Profile,
    definition: &FactoryDefinition,
    body: &JsStr,
    source: FactorySource,
) -> ProfileCandidate {
    let checks = replaced(&definition.checks, &active.checks, domain::stored_check);
    let (instructions, is_template) = if body.is_empty() {
        (active.harness_instructions.clone(), active.instructions_template == Some(true))
    } else {
        (body.well_formed().into_owned(), true)
    };
    let inherited = active.factory.clone().unwrap_or_default();
    let (_, factory) = factory::definition_parts(definition, &inherited);
    let name = definition.name.get().cloned();
    ProfileCandidate {
        name: name.unwrap_or_else(|| generated_name(&active.name, &source.commit)),
        required_ci: replaced(&definition.required_ci, &active.required_ci, String::clone),
        limits: candidate_limits(&active.limits, &definition.limits),
        stages: active.stages.clone(),
        harness_instructions: instructions,
        instructions_template: is_template,
        extensions: active.extensions.clone(),
        parent_id: active.id.clone(),
        workflow: active.workflow.as_ref().map(|workflow| following_workflow(workflow, active, &checks)),
        checks,
        source,
        factory,
    }
}

/// A definition's list over the active one: left out it keeps the active list, null clears it.
fn replaced<T, U: Clone>(list: &Nullable<Vec<T>>, active: &[U], convert: impl Fn(&T) -> U) -> Vec<U> {
    match list {
        Nullable::Absent => active.to_vec(),
        Nullable::Null => Vec::new(),
        Nullable::Value(list) => list.iter().map(convert).collect(),
    }
}

/// A definition's limits over the active ones: a limit left out keeps the active value, a limit written empty (or every
/// limit, with `limits` written empty) returns to the product default.
pub fn candidate_limits(active: &Limits, limits: &Nullable<FactoryDefinitionLimits>) -> Limits {
    let limits = match limits {
        Nullable::Absent => return active.clone(),
        Nullable::Null => return DEFAULT_LIMITS,
        Nullable::Value(limits) => limits,
    };
    Limits {
        rounds: match limits.rounds {
            Nullable::Absent => active.rounds,
            Nullable::Null => DEFAULT_LIMITS.rounds,
            Nullable::Value(rounds) => rounds as f64,
        },
        active_ms: match limits.active_minutes {
            Nullable::Absent => active.active_ms,
            Nullable::Null => DEFAULT_LIMITS.active_ms,
            Nullable::Value(minutes) => minutes as f64 * 60_000.0,
        },
        // A record keeps the default token limit as none, written out or not: a definition filled with the defaults is
        // the same as an empty one.
        tokens: match limits.tokens {
            Nullable::Absent => active.tokens,
            Nullable::Null | Nullable::Value(DEFAULT_TOKEN_LIMIT) => None,
            Nullable::Value(tokens) => Some(tokens as f64),
        },
    }
}

/// The name of a candidate whose definition gives none: the active name, without the suffix of an earlier such
/// candidate, then the definition's path and short commit. The active name is cut to keep the whole within
/// [`NAME_MAX`].
fn generated_name(active: &str, commit: &str) -> String {
    static SUFFIX: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r" · MILO\.md [0-9a-f]{7}$"));
    let suffix = format!(" · {FACTORY_PATH} {}", js::prefix_utf16(commit, 7).well_formed());
    let base = SUFFIX.find(active).map_or(active, |earlier| &active[..earlier.start()]);
    let mut length = suffix.encode_utf16().count();
    let fits = |character: &char| {
        length += character.len_utf16();
        length <= NAME_MAX
    };
    let base: String = base.chars().take_while(fits).collect();
    base + &suffix
}

/// The active workflow, or the default one for the new checks where the active one is the default for the active
/// checks.
fn following_workflow(
    workflow: &ProfileWorkflow,
    active: &Profile,
    checks: &[DevelopmentCheck],
) -> ProfileWorkflow {
    let stages: Vec<Stage> = recast(&active.stages);
    let default = |checks: &[DevelopmentCheck]| -> ProfileWorkflow {
        let checks: Vec<_> = checks.iter().map(domain::registered_check).collect();
        recast(&domain::default_workflow(&stages, &checks))
    };
    if *workflow == default(&active.checks) { default(checks) } else { workflow.clone() }
}

/// A value in the type another contract gives the same data.
fn recast<T: Serialize, U: DeserializeOwned>(value: &T) -> U {
    let value = jsjson::to_value(value).expect("a contract value is JSON");
    jsjson::from_value(value).expect("the contracts share the type")
}
