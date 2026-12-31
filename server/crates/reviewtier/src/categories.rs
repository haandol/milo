use std::sync::LazyLock;

use cstore::FixedCategory;
use regex::Regex;

/// The built-in locations. All are case-insensitive: written in lowercase and matched against the path with its ASCII
/// letters lowered.
macro_rules! location {
    ($name:ident, $pattern:literal) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern($pattern));
    };
}

location!(
    INSTRUCTIONS,
    r"(^|/)(agents\.md|claude\.md|design\.md|\.codex|\.milo|\.claude|\.cursor|\.github/copilot-instructions\.md)(/|$)"
);
location!(
    PERMISSIONS,
    r"(^|/)(auth|authn|authz|authentication|authorization|permissions?|security|secrets?|iam|rbac|acl)(/|\.|$)"
);
location!(POLICY, r"(^|/)(polic(?:y|ies)|rubrics?|review-tiers?)(/|\.|$)");
location!(
    INFRASTRUCTURE,
    r"(^|/)(infra|infrastructure|deploy|deployment|terraform|cdk|helm|k8s|kubernetes|charts|ansible|pulumi)(/|$)|(^|/)(dockerfile[^/]*|docker-compose[^/]*\.ya?ml|compose[^/]*\.ya?ml|cdk\.json|serverless\.ya?ml|template\.ya?ml|samconfig\.toml|procfile|fly\.toml|vercel\.json|netlify\.toml|app\.ya?ml)$|\.tf$|\.tfvars$"
);
location!(
    STORAGE,
    r"(^|/)(migrations?|migrate|schema|schemas|db/(?:migrate|schema)|alembic|flyway|liquibase)(/|$)|(^|/)(schema\.prisma|schema\.rb|structure\.sql)$|\.sql$"
);

/// The fixed categories a path belongs to by the built-in locations Milo always applies in addition to the rubric's, in
/// the order of [`FIXED_CATEGORIES`](crate::FIXED_CATEGORIES): authorization and secret handling, harness instructions,
/// CI and check configuration, policy and rubric definitions, decision documents, infrastructure and deployment files,
/// and storage migrations. Milo's own factory definition is both execution instructions (its prompt template) and check
/// configuration (its checks and required CI). A rubric can add locations; it cannot remove these.
pub fn built_in_fixed_categories(path: &str) -> Vec<FixedCategory> {
    let lowered = path.to_ascii_lowercase();
    let definition = path == domain::FACTORY_PATH;
    [
        (FixedCategory::Permissions, PERMISSIONS.is_match(&lowered) || domain::is_sensitive_path(path)),
        (FixedCategory::Instructions, INSTRUCTIONS.is_match(&lowered) || definition),
        (FixedCategory::Ci, domain::is_check_configuration_path(path) || definition),
        (FixedCategory::Policy, POLICY.is_match(&lowered)),
        (FixedCategory::Contracts, path.starts_with("docs/adr/")),
        (FixedCategory::Infrastructure, INFRASTRUCTURE.is_match(&lowered)),
        (FixedCategory::Storage, STORAGE.is_match(&lowered)),
    ]
    .into_iter()
    .filter_map(|(category, belongs)| belongs.then_some(category))
    .collect()
}
