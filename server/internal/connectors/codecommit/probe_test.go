package codecommit

import (
	"context"
	"encoding/json"
	"errors"
	"reflect"
	"regexp"
	"slices"
	"strconv"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

func code(err error) domain.Code {
	var public *domain.Error
	if errors.As(err, &public) {
		return public.Code
	}
	return ""
}

func wantCode(t *testing.T, err error, want domain.Code) {
	t.Helper()
	if code(err) != want {
		t.Fatalf("error = %v (%q), want %q", err, code(err), want)
	}
	if err != nil && strings.Contains(err.Error(), detail) {
		t.Fatalf("provider detail escaped: %v", err)
	}
}

func boolPtr(b *bool) any {
	if b == nil {
		return nil
	}
	return *b
}

type caps struct{ read, publish, checks, review, merge any }

func capsOf(c cstore.Capabilities) caps {
	review, ok := c.Review.Get()
	var r any
	if ok {
		r = review
	}
	return caps{boolPtr(c.Read), boolPtr(c.Publish), boolPtr(c.Checks), r, boolPtr(c.Merge)}
}

func strategy(c cstore.Capabilities) any {
	if c.MergeStrategy == nil {
		return nil
	}
	return string(*c.MergeStrategy)
}

func noDetail(t *testing.T, value any) {
	t.Helper()
	data, _ := json.Marshal(value)
	if strings.Contains(string(data), "provider detail") {
		t.Fatalf("provider detail escaped: %s", data)
	}
}

func mustProbe(t *testing.T, a *Source, target source.Target) *source.ProbeResult {
	t.Helper()
	result, err := a.Probe(context.Background(), target, credential)
	if err != nil {
		t.Fatal(err)
	}
	return result
}

func TestAssumesTheConfiguredRoleAndConfirmsCIReviewAndFastForwardMerge(t *testing.T) {
	h := newHarness(t)
	result := mustProbe(t, h.adapter(), ciTarget())
	assumed := h.repo.assumed[0]
	if assumed["RoleArn"] != testRole || assumed["ExternalId"] != "milo-external-id" || assumed["DurationSeconds"] != "900" || assumed["RoleSessionName"] != "milo-source" {
		t.Fatalf("assume role input = %v", assumed)
	}
	first := h.repo.calls[0]
	if first.host != "codecommit.ap-northeast-1.amazonaws.com" || !strings.Contains(first.auth, "ASIASYNTHETIC/") || !strings.Contains(first.auth, "/ap-northeast-1/codecommit/") {
		t.Fatalf("CodeCommit call went to %s signed %s", first.host, first.auth)
	}
	builds := h.sent("ListBuildsForProject")
	if len(builds) == 0 || builds[0].host != "codebuild.ap-northeast-1.amazonaws.com" || !strings.Contains(builds[0].auth, "/ap-northeast-1/codebuild/") {
		t.Fatalf("CodeBuild calls = %+v", builds)
	}
	if result.RepositoryID != "codecommit:"+testOrigin+":repo-uuid" || result.Repository != "orders" || result.BranchSHA != h.repo.base || len(result.EnforcedChecks) != 0 || result.EnforcedChecks == nil {
		t.Fatalf("result = %+v", result)
	}
	if got := capsOf(result.Capabilities); got != (caps{true, true, true, true, true}) || strategy(result.Capabilities) != "fast-forward" {
		t.Fatalf("capabilities = %+v %v", got, strategy(result.Capabilities))
	}
	if !reflect.DeepEqual(result.Capabilities.Reasons, []string{"CodeCommit은 PR 라벨을 지원하지 않아 리뷰 등급을 PR 코멘트로만 표시합니다."}) {
		t.Fatalf("reasons = %v", result.Capabilities.Reasons)
	}
	// Capability probes are writes that cannot succeed; nothing changed.
	if !reflect.DeepEqual(h.repo.branches.keys, []string{"main"}) || h.repo.branch("main") != h.repo.base || len(h.repo.pulls) != 0 {
		t.Fatal("a capability probe changed the repository")
	}
}

func TestReadsWhereABranchPointsWithGetBranchOnly(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	head, err := h.adapter().ReadBranch(ctx, connection(), credential, "main")
	if err != nil || head == nil || *head != h.repo.base {
		t.Fatalf("main = %v %v", head, err)
	}
	gone, err := h.adapter().ReadBranch(ctx, connection(), credential, "milo/gone")
	if err != nil || gone != nil {
		t.Fatalf("gone = %v %v", gone, err)
	}
	for _, c := range h.repo.calls {
		if c.name != "GetBranch" {
			t.Fatalf("sent %s", c.name)
		}
	}
	h.repo.before = func(name string, _ map[string]any) error {
		if name == "GetBranch" {
			return fail("ServiceUnavailableException")
		}
		return nil
	}
	sent := len(h.sent("GetBranch"))
	_, err = h.adapter().ReadBranch(ctx, connection(), credential, "main")
	wantCode(t, err, domain.ProviderUnavailable)
	// The SDK never retries: the unavailable read was sent once.
	if n := len(h.sent("GetBranch")) - sent; n != 1 {
		t.Fatalf("GetBranch sent %d times", n)
	}
}

func TestLeavesCIAndMergeUnverifiedWithoutARegisteredProjectOrAnAllowedEndpoint(t *testing.T) {
	h := newHarness(t)
	none := mustProbe(t, h.adapter(), probeTarget())
	if c := capsOf(none.Capabilities); c.checks != nil || c.merge != nil || strategy(none.Capabilities) != nil {
		t.Fatalf("capabilities = %+v", c)
	}
	for _, reason := range []string{"필수 CodeBuild 프로젝트가 등록되지 않아 CI 조회를 확인할 수 없습니다.", "병합 권한은 확인했지만 필수 CodeBuild 결과를 확인할 수 없어 조건부 병합을 사용하지 않습니다."} {
		if !slices.Contains(none.Capabilities.Reasons, reason) {
			t.Fatalf("reasons %v lack %q", none.Capabilities.Reasons, reason)
		}
	}
	h.clearCalls()
	blocked := mustProbe(t, h.adapter(testOrigin), ciTarget())
	if c := capsOf(blocked.Capabilities); c.checks != nil || c.merge != nil || strategy(blocked.Capabilities) != nil {
		t.Fatalf("capabilities = %+v", c)
	}
	if !slices.Contains(blocked.Capabilities.Reasons, "CodeBuild 엔드포인트가 허용되지 않아 CI 조회를 확인할 수 없습니다.") {
		t.Fatalf("reasons = %v", blocked.Capabilities.Reasons)
	}
	if len(h.sent("ListBuildsForProject")) != 0 {
		t.Fatal("reached a CodeBuild endpoint that is not allowed")
	}
}

func TestReportsAnUnknownOrUnreadableCodeBuildProjectAsNoCIAndNoMerge(t *testing.T) {
	h := newHarness(t)
	target := probeTarget()
	target.RequiredCI = []string{"absent-ci"}
	missing := mustProbe(t, h.adapter(), target)
	if c := capsOf(missing.Capabilities); c.checks != false || c.merge != false {
		t.Fatalf("capabilities = %+v", c)
	}
	if !slices.Contains(missing.Capabilities.Reasons, "등록한 CodeBuild 프로젝트 absent-ci을(를) 찾을 수 없습니다.") {
		t.Fatalf("reasons = %v", missing.Capabilities.Reasons)
	}
	h.repo.denied["BatchGetBuilds"] = true
	unreadable := mustProbe(t, h.adapter(), ciTarget())
	if c := capsOf(unreadable.Capabilities); c.checks != false || c.merge != false {
		t.Fatalf("capabilities = %+v", c)
	}
	if !slices.Contains(unreadable.Capabilities.Reasons, "위임된 역할로 CodeBuild 프로젝트 orders-ci의 빌드를 조회할 수 없습니다.") {
		t.Fatalf("reasons = %v", unreadable.Capabilities.Reasons)
	}
}

func TestLeavesCIAndMergeUnverifiedWhenReadingBuildsAnswersUnclearly(t *testing.T) {
	for _, name := range []string{"ServiceUnavailableException", "ThrottlingException", "InvalidInputException", "TimeoutError"} {
		t.Run(name, func(t *testing.T) {
			h := newHarness(t)
			h.repo.before = func(command string, _ map[string]any) error {
				if command == "BatchGetBuilds" {
					return fail(name)
				}
				return nil
			}
			result := mustProbe(t, h.adapter(), ciTarget())
			if c := capsOf(result.Capabilities); c.checks != nil || c.merge != nil || strategy(result.Capabilities) != nil {
				t.Fatalf("capabilities = %+v", c)
			}
			if !slices.Contains(result.Capabilities.Reasons, "필수 CodeBuild 빌드 조회 권한을 확인하지 못했습니다.") {
				t.Fatalf("reasons = %v", result.Capabilities.Reasons)
			}
			noDetail(t, result)
		})
	}
}

func TestLeavesMergeUnverifiedNotRefusedWhenTheFastForwardPermissionAnswerIsUnclear(t *testing.T) {
	h := newHarness(t)
	h.repo.before = func(command string, _ map[string]any) error {
		if command == "MergePullRequestByFastForward" {
			return fail("ServiceUnavailableException")
		}
		return nil
	}
	result := mustProbe(t, h.adapter(), ciTarget())
	if c := capsOf(result.Capabilities); c.checks != true || c.merge != nil || strategy(result.Capabilities) != nil {
		t.Fatalf("capabilities = %+v", c)
	}
	if !slices.Contains(result.Capabilities.Reasons, "PR fast-forward 병합 권한을 조회로 확인하지 못했습니다.") {
		t.Fatalf("reasons = %v", result.Capabilities.Reasons)
	}
}

func TestListsBuildsInTheDefaultNewestFirstOrderWithoutASortOrderPast100Builds(t *testing.T) {
	h := newHarness(t)
	for i := 0; i < 150; i++ {
		h.repo.build("orders-ci", oid("older-"+itoa(i)))
	}
	result := mustProbe(t, h.adapter(), ciTarget())
	if c := capsOf(result.Capabilities); c.checks != true || c.merge != true || strategy(result.Capabilities) != "fast-forward" {
		t.Fatalf("capabilities = %+v", c)
	}
	sent := h.sent("ListBuildsForProject")
	if len(sent) != 1 || !reflect.DeepEqual(sent[0].input, map[string]any{"projectName": "orders-ci"}) {
		t.Fatalf("ListBuildsForProject = %+v", sent)
	}
}

func TestReportsEachDeniedPermissionIndependently(t *testing.T) {
	h := newHarness(t)
	h.repo.denied["CreateCommit"] = true
	h.repo.denied["MergePullRequestByFastForward"] = true
	result := mustProbe(t, h.adapter(), ciTarget())
	if c := capsOf(result.Capabilities); c != (caps{true, false, true, true, false}) {
		t.Fatalf("capabilities = %+v", c)
	}
	if !slices.Contains(result.Capabilities.Reasons, "위임된 역할에 PR fast-forward 병합 권한이 없습니다.") {
		t.Fatalf("reasons = %v", result.Capabilities.Reasons)
	}
	h.repo.denied["CreatePullRequestApprovalRule"] = true
	review := mustProbe(t, h.adapter(), ciTarget())
	if capsOf(review.Capabilities).review != false || !slices.Contains(review.Capabilities.Reasons, "위임된 역할에 승인 규칙 관리·승인 상태 조회·코멘트 권한이 없습니다.") {
		t.Fatalf("review = %+v", review.Capabilities)
	}
	delete(h.repo.denied, "CreatePullRequestApprovalRule")
	h.repo.denied["PostCommentForPullRequest"] = true
	if capsOf(mustProbe(t, h.adapter(), ciTarget()).Capabilities).review != false {
		t.Fatal("a denied comment permission still reads as review")
	}
	h.repo.denied["GetFolder"] = true
	if capsOf(mustProbe(t, h.adapter(), probeTarget()).Capabilities).read != false {
		t.Fatal("a denied folder read still reads as read")
	}
}

var hexCommit = regexp.MustCompile(`^[0-9a-f]{40}$`)

func TestProbesCommentPermissionWithTwoDistinctCommitsThatCannotExist(t *testing.T) {
	h := newHarness(t)
	result := mustProbe(t, h.adapter(), ciTarget())
	if capsOf(result.Capabilities).review != true {
		t.Fatal("review not confirmed")
	}
	probe := h.sent("PostCommentForPullRequest")[0].input
	before, after := str(probe["beforeCommitId"]), str(probe["afterCommitId"])
	if probe["pullRequestId"] != "0" || probe["repositoryName"] != "orders" || !hexCommit.MatchString(before) || !hexCommit.MatchString(after) ||
		before == after || before == h.repo.base || after == h.repo.base {
		t.Fatalf("probe = %v", probe)
	}
	h.repo.intercept = func(name string, _ map[string]any) (any, error, bool) {
		if name == "PostCommentForPullRequest" {
			return nil, fail("BeforeCommitIdAndAfterCommitIdAreSameException"), true
		}
		return nil, nil, false
	}
	refused := mustProbe(t, h.adapter(), ciTarget())
	if c := capsOf(refused.Capabilities); c.read != true || c.publish != true || c.checks != true || c.review != nil {
		t.Fatalf("capabilities = %+v", c)
	}
	if !slices.Contains(refused.Capabilities.Reasons, "승인 규칙 관리·승인 상태 조회·코멘트 권한을 조회로 확인하지 못했습니다.") {
		t.Fatalf("reasons = %v", refused.Capabilities.Reasons)
	}
	if len(h.repo.pulls) != 0 {
		t.Fatal("a probe opened a pull request")
	}
}

func TestLeavesOnlyTheCapabilityAnUnclearAnswerDecidesUnverified(t *testing.T) {
	affected := []struct {
		command      string
		capabilities []string
	}{
		{"GetFolder", []string{"read"}},
		{"CreateBranch", []string{"publish"}},
		{"CreateCommit", []string{"publish"}},
		{"CreatePullRequest", []string{"publish"}},
		{"CreatePullRequestApprovalRule", []string{"review"}},
		{"UpdatePullRequestApprovalRuleContent", []string{"review"}},
		{"DeletePullRequestApprovalRule", []string{"review"}},
		{"GetPullRequestApprovalStates", []string{"review"}},
		{"PostCommentForPullRequest", []string{"review"}},
		{"MergePullRequestByFastForward", []string{"merge"}},
		{"ListBuildsForProject", []string{"checks", "merge"}},
	}
	unclear := []string{"ServiceUnavailableException", "ThrottlingException", "InternalFailure", "TimeoutError",
		"InvalidPullRequestIdException", "InvalidRevisionIdException", "InvalidInputException",
		"BeforeCommitIdAndAfterCommitIdAreSameException", ""}
	for _, item := range affected {
		t.Run(item.command, func(t *testing.T) {
			h := newHarness(t)
			type answer struct {
				label string
				err   error
			}
			var answers []answer
			for _, name := range unclear {
				label := name
				if label == "" {
					label = "an unnamed error"
				}
				answers = append(answers, answer{label, fail(name)})
			}
			// A probe that cannot succeed but does is no evidence either; a successful build listing is.
			if item.command != "ListBuildsForProject" {
				answers = append(answers, answer{"an unexpected success", nil})
			}
			for _, a := range answers {
				h.repo.intercept = func(name string, _ map[string]any) (any, error, bool) {
					if name != item.command {
						return nil, nil, false
					}
					if a.err != nil {
						return nil, a.err, true
					}
					return map[string]any{}, nil, true
				}
				result := mustProbe(t, h.adapter(), ciTarget())
				want := map[string]any{"read": true, "publish": true, "checks": true, "review": true, "merge": true}
				for _, c := range item.capabilities {
					want[c] = nil
				}
				got := capsOf(result.Capabilities)
				if (caps{want["read"], want["publish"], want["checks"], want["review"], want["merge"]}) != got {
					t.Fatalf("%s: capabilities = %+v", a.label, got)
				}
				if slices.Contains(item.capabilities, "merge") && strategy(result.Capabilities) != nil {
					t.Fatalf("%s: merge strategy kept", a.label)
				}
				noDetail(t, result)
			}
			if !reflect.DeepEqual(h.repo.branches.keys, []string{"main"}) || len(h.repo.pulls) != 0 {
				t.Fatal("a capability probe changed the repository")
			}
		})
	}
}

func TestRejectsUnknownRepositoriesBranchesOriginsAndDeniedDelegation(t *testing.T) {
	h := newHarness(t)
	ctx := context.Background()
	other := probeTarget()
	other.Repository = "other"
	_, err := h.adapter().Probe(ctx, other, credential)
	wantCode(t, err, domain.NotFound)
	missing := probeTarget()
	missing.Branch = "missing"
	_, err = h.adapter().Probe(ctx, missing, credential)
	wantCode(t, err, domain.NotReady)
	assumed := h.assumedCount()
	elsewhere := probeTarget()
	elsewhere.Origin = "https://codecommit.us-east-1.amazonaws.com"
	_, err = h.adapter().Probe(ctx, elsewhere, credential)
	wantCode(t, err, domain.InvalidInput)
	_, err = h.adapter().Probe(ctx, probeTarget(), source.Credential{Token: "ghp_not_a_role"})
	wantCode(t, err, domain.NotReady)
	if h.assumedCount() != assumed {
		t.Fatal("assumed a role for a refused connection")
	}
	h.repo.assumeFail = "AccessDenied"
	_, err = h.adapter().Probe(ctx, probeTarget(), credential)
	wantCode(t, err, domain.ProviderDenied)
}

func TestRoutesProvidersAndRefusesProvidersWithoutAnAdapterBeforeAccess(t *testing.T) {
	h := newHarness(t)
	router := source.NewProviders(map[cstore.Provider]source.Port{cstore.Codecommit: h.adapter()})
	result, err := router.Probe(context.Background(), probeTarget(), credential)
	if err != nil || result.Repository != "orders" {
		t.Fatalf("probe = %+v %v", result, err)
	}
	gitlab := probeTarget()
	gitlab.Provider, gitlab.Origin = cstore.Gitlab, "https://gitlab.com"
	_, err = router.Probe(context.Background(), gitlab, credential)
	wantCode(t, err, domain.NotReady)
}

func itoa(i int) string { return strconv.Itoa(i) }
