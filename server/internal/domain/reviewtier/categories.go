package reviewtier

import (
	"regexp"
	"strings"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

// Built-in fixed-category locations; all are case-insensitive and written in lowercase (see js.LowerASCII).
var (
	instructionPath    = regexp.MustCompile(`(^|/)(agents\.md|claude\.md|design\.md|\.codex|\.milo|\.claude|\.cursor|\.github/copilot-instructions\.md)(/|$)`)
	permissionPath     = regexp.MustCompile(`(^|/)(auth|authn|authz|authentication|authorization|permissions?|security|secrets?|iam|rbac|acl)(/|\.|$)`)
	policyPath         = regexp.MustCompile(`(^|/)(polic(?:y|ies)|rubrics?|review-tiers?)(/|\.|$)`)
	infrastructurePath = regexp.MustCompile(`(^|/)(infra|infrastructure|deploy|deployment|terraform|cdk|helm|k8s|kubernetes|charts|ansible|pulumi)(/|$)|(^|/)(dockerfile[^/]*|docker-compose[^/]*\.ya?ml|compose[^/]*\.ya?ml|cdk\.json|serverless\.ya?ml|template\.ya?ml|samconfig\.toml|procfile|fly\.toml|vercel\.json|netlify\.toml|app\.ya?ml)$|\.tf$|\.tfvars$`)
	storagePath        = regexp.MustCompile(`(^|/)(migrations?|migrate|schema|schemas|db/(?:migrate|schema)|alembic|flyway|liquibase)(/|$)|(^|/)(schema\.prisma|schema\.rb|structure\.sql)$|\.sql$`)
)

// BuiltInFixedCategories returns the fixed categories a path belongs to by the built-in locations Milo always
// applies in addition to the rubric's locations, in the order of FixedCategories: authorization and secret
// handling, harness instructions, CI and check configuration, policy and rubric definitions, decision
// documents, infrastructure and deployment files, and storage migrations. Milo's own factory definition is
// both execution instructions (its prompt template) and check configuration (its checks and required CI). A
// rubric can add locations; it cannot remove these.
func BuiltInFixedCategories(path string) []cstore.FixedCategory {
	categories := []cstore.FixedCategory{}
	lowered := js.LowerASCII(path)
	definition := path == domain.FactoryPath
	if permissionPath.MatchString(lowered) || domain.IsSensitivePath(path) {
		categories = append(categories, cstore.Permissions)
	}
	if instructionPath.MatchString(lowered) || definition {
		categories = append(categories, cstore.Instructions)
	}
	if domain.IsCheckConfigurationPath(path) || definition {
		categories = append(categories, cstore.Ci)
	}
	if policyPath.MatchString(lowered) {
		categories = append(categories, cstore.FixedCategoryPolicy)
	}
	if strings.HasPrefix(path, "docs/adr/") {
		categories = append(categories, cstore.Contracts)
	}
	if infrastructurePath.MatchString(lowered) {
		categories = append(categories, cstore.Infrastructure)
	}
	if storagePath.MatchString(lowered) {
		categories = append(categories, cstore.FixedCategoryStorage)
	}
	return categories
}
