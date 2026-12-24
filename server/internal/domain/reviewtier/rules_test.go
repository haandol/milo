package reviewtier

import (
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// The cases of tests/rules-paths.test.ts, the external-check reads of tests/codecommit-source.test.ts and the
// tier constants the provider tests rely on.

func TestRecognizesTestsByTheCommonConventionsOfEachLanguage(t *testing.T) {
	for _, path := range []string{
		"tests/app.test.ts", "src/app.spec.js", "pkg/handler_test.go", "app/test_models.py",
		"src/test/java/com/acme/OrderTest.java", "src/OrderServiceTests.cs", "app/src/test/kotlin/OrderTest.kt",
		"Tests/AppTests/OrderTests.swift", "Sources/App/OrderTests.swift", "src/order_test.cc", "src/OrderTest.cpp",
		"lib/OrderTest.kt", "src/OrderSpec.scala", "src/OrderSpec.groovy", "Classes/OrderSpec.m", "spec/order_spec.rb",
		"lib/order_spec.rb", "lib/order_test.exs", "lib/order_test.dart", "app/src/androidTest/java/com/acme/OrderTest.java",
		"src/integrationTest/java/OrderFlow.java", "src/main/java/com/acme/OrderIT.java", "orders/tests.py",
		"src/orders/tests.rs", "tests/test_orders.rb", "src/components/order.test.vue",
		"src/components/__snapshots__/Total.test.tsx.snap", "src/snapshots/orders__total.snap",
		"tests/__snapshots__/test_total.ambr", "Sources/App/__Snapshots__/OrderTests/testTotal.1.txt",
		"src/OrderTest.testTotal.approved.txt", "pkg/parser/testdata/order.golden",
	} {
		if !domain.IsTestPath(path) {
			t.Errorf("%s is not a test", path)
		}
	}
	for _, path := range []string{
		"src/app.ts", "MILO.md", "AGENTS.md", "src/Testing.java", "src/latest.ts", "src/Latest.kt", "src/Contest.swift",
		"src/GIT.java", "docs/api-spec.yaml", "src/protest.go", "src/snapshot.ts", "docs/snapshots.md",
	} {
		if domain.IsTestPath(path) {
			t.Errorf("%s is a test", path)
		}
	}
}

func TestTellsExternalCiPipelinesApartFromBuildAndTestRunnerSettings(t *testing.T) {
	for _, path := range []string{
		".github/workflows/ci.yml", ".gitlab-ci.yml", ".circleci/config.yml", "buildspec.yml", "Jenkinsfile",
		"azure-pipelines.yml", "bitbucket-pipelines.yml", ".travis.yml",
	} {
		if !domain.IsCiPipelinePath(path) {
			t.Errorf("%s is no CI pipeline", path)
		}
	}
	for _, path := range []string{"package.json", "Makefile", "vitest.config.ts", "scripts/check.sh"} {
		if domain.IsCiPipelinePath(path) {
			t.Errorf("%s is a CI pipeline", path)
		}
	}
}

func remotePull(checks ...cstore.CiCheck) *cstore.RemotePull {
	return &cstore.RemotePull{HeadSHA: "head", BaseSHA: "base", Checks: checks}
}

func ciCheck(status cstore.CiCheckStatus, trusted bool) cstore.CiCheck {
	return cstore.CiCheck{Name: "orders-ci", Status: status, Trusted: trusted, Enforced: trusted, HeadSHA: "head", BaseSHA: ptr("base")}
}

func TestPassesExternalChecksOnlyForTrustedPassedResultsOfTheExactHeadAndTarget(t *testing.T) {
	required := []string{"orders-ci"}
	if !domain.ExternalChecksPassed(required, remotePull(ciCheck(cstore.CiCheckStatusPassed, true))) {
		t.Fatal("a trusted passed check of the head did not pass")
	}
	otherHead, otherBase, unenforced := ciCheck(cstore.CiCheckStatusPassed, true), ciCheck(cstore.CiCheckStatusPassed, true), ciCheck(cstore.CiCheckStatusPassed, true)
	otherHead.HeadSHA, otherBase.BaseSHA, unenforced.Enforced = "older", nil, false
	for _, pull := range []*cstore.RemotePull{
		remotePull(ciCheck(cstore.CiCheckStatusFailed, true)), remotePull(ciCheck(cstore.CiCheckStatusUnknown, false)),
		remotePull(ciCheck(cstore.CiCheckStatusPassed, false)), remotePull(otherHead), remotePull(otherBase),
		remotePull(unenforced), remotePull(),
	} {
		if domain.ExternalChecksPassed(required, pull) {
			t.Fatalf("%+v passed", pull.Checks)
		}
	}
	if domain.ExternalChecksPassed(nil, remotePull(ciCheck(cstore.CiCheckStatusPassed, true))) {
		t.Fatal("an empty requirement passed")
	}
}

func TestJudgesABootstrapChangeByItsRegisteredChecks(t *testing.T) {
	if !domain.BootstrapChange(cstore.RunKindChange, nil) || domain.BootstrapChange(cstore.RunKindReview, nil) ||
		domain.BootstrapChange(cstore.RunKindChange, []cstore.DevelopmentCheck{{Name: "test", Command: []string{"npm", "test"}}}) {
		t.Fatal("bootstrap change misjudged")
	}
}

func TestOwnsOnlyTheMiloTierLabelsAndComment(t *testing.T) {
	if TierLabelName(Medium) != "milo:review-medium" || !IsTierLabel("milo:review-high") || IsTierLabel("review-high") {
		t.Fatal("tier labels misnamed")
	}
	if TierCommentMarker != "<!-- milo-review-tier -->" {
		t.Fatal("tier comment marker changed")
	}
}

func TestTellsPullTasksApartFromWorkflowRuns(t *testing.T) {
	for _, kind := range []cstore.RunKind{cstore.RunKindPullReview, cstore.PullCheck, cstore.PullLand, cstore.PullRepair} {
		if !IsPullTask(kind) || IsWorkflowRun(kind) {
			t.Fatalf("%s is no pull task", kind)
		}
	}
	if IsPullTask(cstore.RunKindChange) || !IsWorkflowRun(cstore.RunKindChange) {
		t.Fatal("a change is a pull task")
	}
}

func TestAppliesTiersOnlyOnACodeCommitProjectInApplyMode(t *testing.T) {
	project := func(provider cstore.Provider, mode *cstore.ProjectReviewMode) *cstore.Project {
		return &cstore.Project{Connection: cstore.SourceConnection{Provider: provider}, ReviewMode: mode}
	}
	if ReviewMode(project(cstore.Codecommit, nil)) != cstore.Manual {
		t.Fatal("an unset mode is not manual")
	}
	if !AppliesOnCodeCommit(project(cstore.Codecommit, ptr(cstore.Apply))) ||
		AppliesOnCodeCommit(project(cstore.ProviderGithub, ptr(cstore.Apply))) ||
		AppliesOnCodeCommit(project(cstore.Codecommit, ptr(cstore.Display))) {
		t.Fatal("apply mode misjudged")
	}
}
