//! The settings of a definition: Milo's own keys and the keys of Symphony that Milo honours, in Symphony's spelling. Each
//! may be left out to keep the active profile's value, or written empty to clear it.

use std::sync::LazyLock;

use domain::{
    Bounds, CHECK_KINDS, CHECK_TIMEOUT_MS, FACTORY_HOOK_TIMEOUT_MS, FACTORY_MAX_ACTIVE_MINUTES,
    FACTORY_READ_TIMEOUT_MS, FACTORY_RETRY_BACKOFF_MS, FACTORY_STALL_MS, FACTORY_TURNS, MAX_TOKEN_LIMIT,
    UI_TEST_ACCOUNTS_MAX, UI_TEST_FIXTURE_MAX, UI_TEST_SEED_SECONDS,
};
use regex::Regex;

use crate::settings::{BY_STATE, CONCURRENCY, MAX_ROUNDS, METRIC_WINDOW_DAYS, POLL_MS, TOOLS_MAX, TURN_TIMEOUT_MS};
use crate::timezone::is_time_zone;
use crate::validator::{Issue, Length, Schema, Shape, Text};
use crate::values::{Members, Values};

/// The longest script of a hook.
const HOOK_MAX: usize = 20_000;

/// The most names in a list of ticket states or labels.
const NAMES_MAX: usize = 50;

pub(crate) static DEFINITION: LazyLock<Schema> = LazyLock::new(definition);

macro_rules! patterns {
    ($($name:ident = $pattern:literal;)*) => {
        $(static $name: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern($pattern));)*
    };
}

patterns! {
    ACCOUNT_NAME = r"^[a-z][a-z0-9-]{0,31}$";
    DIGIT = r"[0-9]";
    FIXTURE = r"^[^\x00-\x1f\x7f]+$";
    ROLE = r"^[a-z]{1,40}$";
    ROUTE = r"^/[A-Za-z0-9._~!$&'()*+,;=:@%/?#-]*$";
    TEST_ID = r"^[A-Za-z0-9_.:-]{1,100}$";
    TIME = r"^([01][0-9]|2[0-3]):[0-5][0-9]$";
    TOOL_NAME = r"^[a-z0-9][a-z0-9.-]{0,63}$";
    VERSION = r"^[A-Za-z0-9][A-Za-z0-9.+-]*$";
}

/// Whether the name may name an account of a UI test: lower-case letters, digits and `-`, a letter first, and never
/// `constructor`, which names a member every JavaScript object has.
pub fn is_account_name(name: &str) -> bool {
    ACCOUNT_NAME.is_match(name) && name != "constructor"
}

fn definition() -> Schema {
    let check = object(vec![
        ("name", text(1, 200).into()),
        ("command", list(text_up_to(4000).into(), Some(1), 100)),
        ("kind", optional(Schema::OneOf(CHECK_KINDS.map(|kind| kind.as_str()).to_vec()))),
        ("timeoutMs", optional(integer(CHECK_TIMEOUT_MS))),
    ]);
    let label = Text { is_trimmed: true, ..text_up_to(100) };
    section(vec![
        ("name", Text { is_trimmed: true, ..text(1, 200) }.into()),
        ("checks", list(check, None, 30)),
        ("requiredCi", list(text(1, 200).into(), None, 100)),
        (
            "limits",
            section(vec![
                ("rounds", between(1, MAX_ROUNDS)),
                ("activeMinutes", between(1, FACTORY_MAX_ACTIVE_MINUTES)),
                ("tokens", between(1, MAX_TOKEN_LIMIT)),
            ]),
        ),
        (
            "tracker",
            section(vec![
                ("writeBack", Schema::Boolean),
                (
                    "states",
                    section(vec![
                        ("ticketReviewed", state_name().into()),
                        ("started", state_name().into()),
                        ("review", state_name().into()),
                        ("done", state_name().into()),
                    ]),
                ),
                ("active_states", names(state_name().into(), false)),
                ("terminal_states", names(state_name().into(), false)),
                ("required_labels", names(label.into(), true)),
            ]),
        ),
        ("landing", section(vec![("enabled", Schema::Boolean), ("ciRetries", between(0, 1))])),
        (
            "preview",
            section(vec![
                ("command", command()),
                ("port", between(1024, 65535)),
                ("routes", list(route(), Some(1), 5)),
                ("readySeconds", between(1, 120)),
            ]),
        ),
        ("uiTest", ui_test()),
        ("polling", section(vec![("interval_ms", of_symphony(POLL_MS))])),
        (
            "agent",
            section(vec![
                ("max_concurrent_agents", of_symphony(CONCURRENCY)),
                (
                    BY_STATE,
                    Schema::Record {
                        key: state_name(),
                        value: Box::new(Schema::Digits(Box::new(integer(CONCURRENCY)))),
                        rule: None,
                    },
                ),
                ("max_turns", of_symphony(FACTORY_TURNS)),
                ("max_retry_backoff_ms", of_symphony(FACTORY_RETRY_BACKOFF_MS)),
            ]),
        ),
        (
            "codex",
            section(vec![
                ("stall_timeout_ms", Schema::Digits(Box::new(Schema::ZeroOr(Box::new(integer(FACTORY_STALL_MS)))))),
                ("turn_timeout_ms", of_symphony(TURN_TIMEOUT_MS)),
                ("read_timeout_ms", of_symphony(FACTORY_READ_TIMEOUT_MS)),
            ]),
        ),
        (
            "hooks",
            section(vec![
                ("after_create", text(1, HOOK_MAX).into()),
                ("before_run", text(1, HOOK_MAX).into()),
                ("after_run", text(1, HOOK_MAX).into()),
                ("before_remove", text(1, HOOK_MAX).into()),
                ("timeout_ms", of_symphony(FACTORY_HOOK_TIMEOUT_MS)),
            ]),
        ),
        ("tools", tools()),
        ("schedule", schedule()),
        (
            "metrics",
            section(vec![
                ("goal", Schema::OneOf(vec!["completion_rate", "ci_first_pass"])),
                ("tension", Schema::OneOf(vec!["cost", "rounds"])),
                ("window_days", of_symphony(METRIC_WINDOW_DAYS)),
            ]),
        ),
    ])
}

/// An object of settings each of which may be written empty.
fn section(fields: Shape) -> Schema {
    object(fields.into_iter().map(|(key, schema)| (key, Schema::Clearable(Box::new(schema)))).collect())
}

fn object(fields: Shape) -> Schema {
    Schema::Object { fields, rule: None }
}

fn optional(schema: Schema) -> Schema {
    Schema::Optional(Box::new(schema))
}

fn list(item: Schema, min: Option<usize>, max: usize) -> Schema {
    Schema::List { item: Box::new(item), length: Length { min, max: Some(max) } }
}

fn text(min: usize, max: usize) -> Text {
    Text { length: Length { min: Some(min), max: Some(max) }, ..Text::default() }
}

fn text_up_to(max: usize) -> Text {
    Text { length: Length { min: None, max: Some(max) }, ..Text::default() }
}

/// A text the pattern judges alone.
fn matching(pattern: &'static LazyLock<Regex>, message: &'static str) -> Schema {
    Text { patterns: vec![(pattern, message)], ..Text::default() }.into()
}

/// A state of a tracker's tickets.
pub(crate) fn state_name() -> Text {
    Text { is_trimmed: true, ..text(1, 100) }
}

fn names(name: Schema, keeps_blank: bool) -> Schema {
    Schema::Names { list: Box::new(list(name, None, NAMES_MAX)), keeps_blank }
}

fn integer(bounds: Bounds) -> Schema {
    Schema::Integer { bounds, of_symphony: false }
}

fn between(min: i64, max: i64) -> Schema {
    integer(Bounds { default: min, min, max })
}

/// A whole number of Symphony. Only a value that Symphony refuses fails here, since reading a definition moves the others
/// into the bounds.
fn of_symphony(bounds: Bounds) -> Schema {
    Schema::Digits(Box::new(Schema::Integer { bounds, of_symphony: true }))
}

fn command() -> Schema {
    list(text(1, 4000).into(), Some(1), 100)
}

fn route() -> Schema {
    let patterns = vec![(&ROUTE, "a route is an absolute path such as /orders")];
    Text { patterns, ..text_up_to(500) }.into()
}

/// The language tools of the project by their name in mise, each with its version.
fn tools() -> Schema {
    let version = Text {
        patterns: vec![
            (&VERSION, r#"a version holds only letters, digits, ".", "+" and "-""#),
            (&DIGIT, "a version names explicit numbers, never an alias such as latest"),
        ],
        refusal: Some(r#"a version is a quoted string such as "3.13""#),
        ..text_up_to(64)
    };
    let rule = |_: &Values, tools: &Members| {
        let is_name = |name: &str| TOOL_NAME.is_match(name);
        let message = "a tool is a mise registry name such as python, never a backend, URL or path";
        name_issues(tools, TOOLS_MAX, "tools", is_name, message)
    };
    Schema::Record { key: Text::default(), value: Box::new(version.into()), rule: Some(rule) }
}

/// The local accounts a UI test's seed makes, by name.
fn accounts() -> Schema {
    let fixture = || Text {
        patterns: vec![(&FIXTURE, "a value holds no control characters")],
        ..text(1, UI_TEST_FIXTURE_MAX)
    };
    let account = object(vec![("username", fixture().into()), ("password", fixture().into())]);
    let rule = |_: &Values, accounts: &Members| {
        let message = r#"an account name is lowercase letters, digits and "-""#;
        name_issues(accounts, UI_TEST_ACCOUNTS_MAX, "accounts", is_account_name, message)
    };
    Schema::Record { key: Text::default(), value: Box::new(account), rule: Some(rule) }
}

/// The issues of a record that has too many entries or entries whose key is no name.
fn name_issues(
    entries: &Members,
    max: usize,
    of: &str,
    is_name: impl Fn(&str) -> bool,
    message: &'static str,
) -> Vec<Issue> {
    let too_many = (entries.len() > max).then(|| Issue::new(format!("at most {max} {of}")));
    let misnamed = entries.iter().filter(|(name, _)| !name.to_str().is_some_and(&is_name));
    too_many.into_iter().chain(misnamed.map(|(name, _)| Issue::new(message).at(name.clone()))).collect()
}

fn schedule() -> Schema {
    let rule = |values: &Values, schedule: &Members| {
        let text = |key| schedule.get(key).and_then(|value| values.string(value)?.to_str());
        let unit = text("unit");
        let mut issues = Vec::new();
        if !text("timezone").is_some_and(is_time_zone) {
            issues.push(Issue::new("Unknown time zone.").at("timezone"));
        }
        if (unit == Some("week")) != schedule.has("weekday") {
            issues.push(Issue::new("A weekly schedule names exactly its weekday.").at("weekday"));
        }
        if (unit == Some("month")) != schedule.has("monthDay") {
            issues.push(Issue::new("A monthly schedule names exactly its day.").at("monthDay"));
        }
        issues
    };
    let fields = vec![
        ("unit", Schema::OneOf(vec!["day", "week", "month"])),
        ("time", matching(&TIME, r"Invalid string: must match pattern /^([01]\d|2[0-3]):[0-5]\d$/")),
        ("timezone", text(1, 64).into()),
        ("weekday", optional(between(0, 6))),
        ("monthDay", optional(between(1, 28))),
    ];
    Schema::Object { fields, rule: Some(rule) }
}

/// The report of a UI test over the preview. It is one value, which replaces an inherited one whole.
fn ui_test() -> Schema {
    // The sign-in the runner performs before a UI test that names an account.
    let login = object(vec![
        ("route", route()),
        ("username", ui_target()),
        ("password", ui_target()),
        ("submit", ui_target()),
        ("success", optional(ui_assertion())),
    ]);
    object(vec![
        ("seed", optional(command())),
        ("seedSeconds", optional(integer(UI_TEST_SEED_SECONDS))),
        ("accounts", optional(accounts())),
        ("login", optional(login)),
    ])
}

/// The element a step of a UI test operates or checks: by its accessible role and name, its accessible name, or its
/// `data-testid`.
fn ui_target() -> Schema {
    let by = |by| ("by", Schema::OneOf(vec![by]));
    let role = matching(&ROLE, "Invalid string: must match pattern /^[a-z]{1,40}$/");
    let test_id = matching(&TEST_ID, "Invalid string: must match pattern /^[A-Za-z0-9_.:-]{1,100}$/");
    Schema::Choice {
        key: "by",
        options: vec![
            ("role", object(vec![by("role"), ("role", role), ("name", text(1, 200).into())])),
            ("name", object(vec![by("name"), ("name", text(1, 200).into())])),
            ("testId", object(vec![by("testId"), ("testId", test_id)])),
        ],
    }
}

/// What a step of a UI test checks: an element that is shown or hidden, a text on the page, or the page's path.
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
