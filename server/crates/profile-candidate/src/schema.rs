//! What a profile candidate holds.

use std::sync::LazyLock;

use domain::{
    Bounds, CHECK_KINDS, CHECK_TIMEOUT_MS, FACTORY_HOOK_TIMEOUT_MS, FACTORY_RETRY_BACKOFF_MS, FACTORY_TURNS,
    MAX_TOKEN_LIMIT, UI_TEST_ACCOUNTS_MAX, UI_TEST_FIXTURE_MAX, UI_TEST_SEED_SECONDS, normalize_name,
};
use factory::{METRIC_WINDOW_DAYS, TOOLS_MAX, is_account_name};
use jsjson::{JsStr, Object, Value};
use regex::Regex;
use workscope::ticket::REVIEW_LABEL;

use crate::validator::{Issue, Length, Schema, Shape, Text};

/// Why the UI test of a candidate without a preview is refused: it drives the app the preview starts.
pub const UI_TEST_WITHOUT_PREVIEW: &str = "a UI test needs the preview that starts its app";

/// The longest text, in code points.
const TEXT_MAX: usize = 100_000;

/// The longest script of a hook.
const HOOK_MAX: usize = 20_000;

/// The most names in a list of ticket states or labels.
const NAMES_MAX: usize = 50;

pub(crate) static CANDIDATE: LazyLock<Schema> = LazyLock::new(candidate);

macro_rules! patterns {
    ($($name:ident = $pattern:literal;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern($pattern));)*
    };
}

patterns! {
    COMMIT = r"^[a-f0-9]{40}(?:[a-f0-9]{24})?$";
    DIGIT = r"[0-9]";
    FIXTURE = r"^[^\x00-\x1f\x7f]+$";
    ROLE = r"^[a-z]{1,40}$";
    ROUTE = r"^/[A-Za-z0-9._~!$&'()*+,;=:@%/?#-]*$";
    SHA256 = r"^[a-f0-9]{64}$";
    TEST_ID = r"^[A-Za-z0-9_.:-]{1,100}$";
    TOOL_NAME = r"^[a-z0-9][a-z0-9.-]{0,63}$";
    VERSION = r"^[A-Za-z0-9][A-Za-z0-9.+-]*$";
}

fn candidate() -> Schema {
    let commit = matching(
        |text| COMMIT.is_match(text),
        "Invalid string: must match pattern /^[a-f0-9]{40}(?:[a-f0-9]{24})?$/",
    );
    let digest = matching(|text| SHA256.is_match(text), "Invalid string: must match pattern /^[a-f0-9]{64}$/");
    let source = object(vec![
        ("path", text(1, 200).into()),
        ("commit", commit),
        ("digest", text(1, 200).into()),
        ("contentDigest", optional(digest)),
    ]);
    object(vec![
        ("name", text(1, 200).into()),
        ("checks", list(check())),
        ("requiredCi", list(Text { length: Length { min: Some(1), max: None }, ..Text::default() }.into())),
        (
            "limits",
            object(vec![
                ("activeMs", Schema::PositiveInteger),
                ("rounds", Schema::PositiveInteger),
                ("tokens", optional(between(1, MAX_TOKEN_LIMIT))),
            ]),
        ),
        ("stages", list(Schema::OneOf(vec!["baseline", "ontology", "analysis", "decision", "change"]))),
        ("harnessInstructions", text_up_to(TEXT_MAX).into()),
        ("extensions", list(Text::default().into())),
        ("parentId", nullable(Text::default().into())),
        ("workflow", optional(workflow())),
        ("source", optional(nullable(source))),
        ("factory", optional(factory_settings())),
        ("instructionsTemplate", optional(Schema::Boolean)),
    ])
}

fn object(fields: Shape) -> Schema {
    Schema::Object { fields, rule: None }
}

fn optional(schema: Schema) -> Schema {
    Schema::Optional(Box::new(schema))
}

fn nullable(schema: Schema) -> Schema {
    Schema::Nullable(Box::new(schema))
}

fn list(item: Schema) -> Schema {
    bounded_list(item, None, None)
}

fn bounded_list(item: Schema, min: Option<usize>, max: Option<usize>) -> Schema {
    Schema::List { item: Box::new(item), length: Length { min, max }, rule: None }
}

fn text(min: usize, max: usize) -> Text {
    Text { length: Length { min: Some(min), max: Some(max) }, ..Text::default() }
}

fn text_up_to(max: usize) -> Text {
    Text { length: Length { min: None, max: Some(max) }, ..Text::default() }
}

/// A text the rule judges alone.
fn matching(rule: fn(&str) -> bool, message: &'static str) -> Schema {
    Text { rules: vec![(rule, message)], ..Text::default() }.into()
}

fn between(min: i64, max: i64) -> Schema {
    Schema::Integer(Bounds { default: min, min, max })
}

fn id() -> Schema {
    text(1, 200).into()
}

fn ids() -> Schema {
    list(id())
}

fn some_ids() -> Schema {
    bounded_list(id(), Some(1), None)
}

/// A relative path of the repository.
fn path() -> Schema {
    let is_relative = |path: &str| {
        !path.starts_with('/')
            && !path.contains(|character| character == '\\' || character < ' ')
            && path.split('/').all(|segment| !matches!(segment, "" | "." | ".."))
    };
    Text { rules: vec![(is_relative, "Relative repository path required")], ..text(1, 2000) }.into()
}

fn check() -> Schema {
    object(vec![
        ("name", text(1, 200).into()),
        ("command", bounded_list(text_up_to(4000).into(), Some(1), Some(100))),
        ("kind", optional(Schema::OneOf(CHECK_KINDS.map(|kind| kind.as_str()).to_vec()))),
        ("timeoutMs", optional(Schema::Integer(CHECK_TIMEOUT_MS))),
    ])
}

fn workflow() -> Schema {
    let stage = || Schema::OneOf(vec!["baseline", "ontology", "analysis", "decision", "change", "review"]);
    let precondition = Schema::OneOf(vec![
        "current_authority",
        "fixed_basis",
        "current_merge_policy",
        "cumulative_budget",
        "adopted_baseline",
        "ontology_enabled",
        "analyzed_request",
        "approval_on_new_contract",
        "registered_development_checks",
    ]);
    let stop_rule = Schema::OneOf(vec![
        "authority_lost",
        "project_inactive",
        "cancelled",
        "basis_changed",
        "budget_exhausted",
        "termination_unknown",
        "outcome_unknown",
        "approval_missing",
        "check_failed",
        "scope_changed",
    ]);
    let statement =
        || Text { rules: vec![(|text| !JsStr::new(text).trim().is_empty(), "Invalid input")], ..text(1, TEXT_MAX) };
    let step = object(vec![
        ("id", id()),
        ("stage", stage()),
        ("purpose", statement().into()),
        ("responsibility", statement().into()),
        ("inputs", some_ids()),
        ("outputs", some_ids()),
        ("preconditions", list(precondition)),
        ("requiredChecks", list(check())),
        ("stopRules", list(stop_rule)),
        ("contextIds", ids()),
        ("ruleIds", ids()),
        ("adrPaths", list(path())),
        ("decisionIds", ids()),
    ]);
    object(vec![
        ("entries", list(object(vec![("stage", stage()), ("stepId", id())]))),
        ("steps", list(step)),
        ("handoffs", list(object(vec![("from", id()), ("to", id()), ("artifacts", some_ids())]))),
        ("references", optional(references())),
    ])
}

/// The revisions of the baseline, the ontology and the decisions a workflow was written against, and the documents it
/// quotes.
fn references() -> Schema {
    let revision = |more: Shape| {
        object([("id", id()), ("revision", Schema::PositiveInteger)].into_iter().chain(more).collect())
    };
    let digest = || text(1, TEXT_MAX).into();
    let evidence = object(vec![
        ("path", Schema::AnyOf(vec![path(), Schema::OneOf(vec!["milo://request"])])),
        ("digest", digest()),
        ("quote", text_up_to(4000).into()),
    ]);
    object(vec![
        ("baseline", revision(vec![("sourceSha", id())])),
        ("ontology", optional(revision(vec![]))),
        ("contextIds", ids()),
        ("ruleIds", ids()),
        ("adrs", list(evidence)),
        ("decisions", list(revision(vec![("digest", digest())]))),
    ])
}

fn factory_settings() -> Schema {
    let hook = || optional(text(1, HOOK_MAX).into());
    let has_preview = |settings: &Object| {
        let is_missing = settings.has("uiTest") && !settings.has("preview");
        is_missing.then(|| Issue::new(UI_TEST_WITHOUT_PREVIEW).at("uiTest")).into_iter().collect()
    };
    let fields = vec![
        ("tracker", optional(tracker())),
        (
            "landing",
            optional(object(vec![("enabled", optional(Schema::Boolean)), ("ciRetries", optional(between(0, 1)))])),
        ),
        (
            "preview",
            optional(object(vec![
                ("command", command()),
                ("port", between(1024, 65535)),
                ("routes", bounded_list(route(), Some(1), Some(5))),
                ("readySeconds", optional(between(1, 120))),
            ])),
        ),
        ("uiTest", optional(ui_test())),
        (
            "agent",
            optional(object(vec![
                ("maxTurns", optional(Schema::Integer(FACTORY_TURNS))),
                ("retryBackoffMaxMs", optional(Schema::Integer(FACTORY_RETRY_BACKOFF_MS))),
            ])),
        ),
        (
            "hooks",
            optional(object(vec![
                ("afterCreate", hook()),
                ("beforeRun", hook()),
                ("afterRun", hook()),
                ("beforeRemove", hook()),
                ("timeoutMs", optional(Schema::Integer(FACTORY_HOOK_TIMEOUT_MS))),
            ])),
        ),
        ("tools", optional(tools())),
        (
            "metrics",
            optional(object(vec![
                ("goal", Schema::OneOf(vec!["completion_rate", "ci_first_pass"])),
                ("tension", Schema::OneOf(vec!["cost", "rounds"])),
                ("windowDays", Schema::Integer(METRIC_WINDOW_DAYS)),
            ])),
        ),
    ];
    Schema::Object { fields, rule: Some(has_preview) }
}

fn tracker() -> Schema {
    let state = || Text { is_trimmed: true, ..text(1, 100) }.into();
    let states = || optional(bounded_list(state(), None, Some(NAMES_MAX)));
    let label = Text { is_trimmed: true, ..text_up_to(100) };
    let has_no_review_label = |labels: &[Value]| {
        let is_review_label = |label: &JsStr| normalize_name(&label.well_formed()) == REVIEW_LABEL;
        let has_one = labels.iter().filter_map(Value::as_js).any(is_review_label);
        let message = format!("{REVIEW_LABEL} is Milo's ticket review label and cannot be a required label");
        has_one.then(|| Issue::new(message)).into_iter().collect()
    };
    object(vec![
        ("writeBack", optional(Schema::Boolean)),
        (
            "states",
            optional(object(vec![
                ("ticketReviewed", optional(state())),
                ("started", optional(state())),
                ("review", optional(state())),
                ("done", optional(state())),
            ])),
        ),
        ("activeStates", states()),
        ("terminalStates", states()),
        (
            "requiredLabels",
            optional(Schema::List {
                item: Box::new(label.into()),
                length: Length { min: None, max: Some(NAMES_MAX) },
                rule: Some(has_no_review_label),
            }),
        ),
    ])
}

fn command() -> Schema {
    bounded_list(text(1, 4000).into(), Some(1), Some(100))
}

fn route() -> Schema {
    let rules: Vec<(fn(&str) -> bool, _)> =
        vec![(|text| ROUTE.is_match(text), "a route is an absolute path such as /orders")];
    Text { rules, ..text_up_to(500) }.into()
}

/// The language tools of the project by their name in mise, each with its version.
fn tools() -> Schema {
    let version = Text {
        rules: vec![
            (|text| VERSION.is_match(text), r#"a version holds only letters, digits, ".", "+" and "-""#),
            (|text| DIGIT.is_match(text), "a version names explicit numbers, never an alias such as latest"),
        ],
        refusal: Some(r#"a version is a quoted string such as "3.13""#),
        ..text_up_to(64)
    };
    let names = |tools: &Object| {
        let is_name = |name: &str| TOOL_NAME.is_match(name);
        let message = "a tool is a mise registry name such as python, never a backend, URL or path";
        name_issues(tools, TOOLS_MAX, "tools", is_name, message)
    };
    Schema::Record { value: Box::new(version.into()), rule: Some(names) }
}

/// The report of a UI test over the preview: its local accounts, the command that seeds them and how one signs in.
fn ui_test() -> Schema {
    let fixture = || Text {
        rules: vec![(|text| FIXTURE.is_match(text), "a value holds no control characters")],
        ..text(1, UI_TEST_FIXTURE_MAX)
    };
    let account = object(vec![("username", fixture().into()), ("password", fixture().into())]);
    let names = |accounts: &Object| {
        let message = r#"an account name is lowercase letters, digits and "-""#;
        name_issues(accounts, UI_TEST_ACCOUNTS_MAX, "accounts", is_account_name, message)
    };
    let login = object(vec![
        ("route", route()),
        ("username", ui_target()),
        ("password", ui_target()),
        ("submit", ui_target()),
        ("success", optional(ui_assertion())),
    ]);
    object(vec![
        ("seed", optional(command())),
        ("seedSeconds", optional(Schema::Integer(UI_TEST_SEED_SECONDS))),
        ("accounts", optional(Schema::Record { value: Box::new(account), rule: Some(names) })),
        ("login", optional(login)),
    ])
}

/// The issues of a record that has too many entries or entries whose key is no name.
fn name_issues(
    entries: &Object,
    max: usize,
    of: &str,
    is_name: impl Fn(&str) -> bool,
    message: &'static str,
) -> Vec<Issue> {
    let too_many = (entries.len() > max).then(|| Issue::new(format!("at most {max} {of}")));
    let misnamed = entries.keys().filter(|name| !name.to_str().is_some_and(&is_name));
    too_many.into_iter().chain(misnamed.map(|name| Issue::new(message).at(name))).collect()
}

/// The element a sign-in operates or checks: by its accessible role and name, its accessible name, or its
/// `data-testid`.
fn ui_target() -> Schema {
    let by = |by| ("by", Schema::OneOf(vec![by]));
    let role = matching(|text| ROLE.is_match(text), "Invalid string: must match pattern /^[a-z]{1,40}$/");
    let test_id =
        matching(|text| TEST_ID.is_match(text), "Invalid string: must match pattern /^[A-Za-z0-9_.:-]{1,100}$/");
    Schema::Choice {
        key: "by",
        options: vec![
            ("role", object(vec![by("role"), ("role", role), ("name", text(1, 200).into())])),
            ("name", object(vec![by("name"), ("name", text(1, 200).into())])),
            ("testId", object(vec![by("testId"), ("testId", test_id)])),
        ],
    }
}

/// What shows that a sign-in succeeded: an element that is shown or hidden, a text on the page, or the page's path.
fn ui_assertion() -> Schema {
    let kind = |kind| ("kind", Schema::OneOf(vec![kind]));
    Schema::Choice {
        key: "kind",
        options: vec![
            ("visible", object(vec![kind("visible"), ("target", ui_target())])),
            ("hidden", object(vec![kind("hidden"), ("target", ui_target())])),
            ("text", object(vec![kind("text"), ("text", text(1, 1000).into())])),
            ("path", object(vec![kind("path"), ("route", route())])),
        ],
    }
}
