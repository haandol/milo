package codecommit

import (
	"context"
	"reflect"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/domain"
)

func (h *harness) verify(t *testing.T, a *Source, identity string) *source.ReviewerCheck {
	t.Helper()
	check, err := a.VerifyReviewer(context.Background(), connection(), credential, identity)
	if err != nil {
		t.Fatal(err)
	}
	return check
}

func lastInput(calls []call) map[string]any {
	if len(calls) == 0 {
		return nil
	}
	return calls[len(calls)-1].input
}

func TestAcceptsSameAccountIAMUsersAndIdentityCenterSessionsWithTheirCanonicalARNs(t *testing.T) {
	h := newHarness(t)
	session := "arn:aws:sts::123456789012:assumed-role/" + strings.ToLower(ssoRole) + "/bob@example.com"
	canonicalSession := "arn:aws:sts::123456789012:assumed-role/" + ssoRole + "/bob@example.com"
	h.repo.decisions[alice] = "allowed"
	h.repo.decisions[ssoRoleARN] = "allowed"
	got := h.verify(t, h.adapter(), "arn:aws:iam::123456789012:user/alice")
	if !reflect.DeepEqual(got, &source.ReviewerCheck{Identity: alice, DisplayName: alice, Person: source.Ptr(true), Access: source.Ptr(true), Reasons: []string{}}) {
		t.Fatalf("check = %+v", got)
	}
	if !reflect.DeepEqual(lastInput(h.sent("GetUser")), map[string]any{"UserName": "alice"}) {
		t.Fatalf("GetUser = %v", lastInput(h.sent("GetUser")))
	}
	simulated := h.sent("SimulatePrincipalPolicy")
	if !reflect.DeepEqual(lastInput(simulated), map[string]any{
		"PolicySourceArn": alice,
		"ActionNames":     []any{"codecommit:GetPullRequest", "codecommit:UpdatePullRequestApprovalState"},
		"ResourceArns":    []any{repositoryARN},
	}) || simulated[0].host != "iam.amazonaws.com" || !strings.Contains(simulated[0].auth, "/us-east-1/iam/") {
		t.Fatalf("SimulatePrincipalPolicy = %+v", simulated)
	}
	// A differently cased or pathed entry of the same user resolves to the one canonical ARN.
	if h.verify(t, h.adapter(), "arn:aws:iam::123456789012:user/x/ALICE").Identity != alice {
		t.Fatal("not resolved to the canonical ARN")
	}
	got = h.verify(t, h.adapter(), session)
	if !reflect.DeepEqual(got, &source.ReviewerCheck{Identity: canonicalSession, DisplayName: canonicalSession, Person: source.Ptr(true), Access: source.Ptr(true), Reasons: []string{}}) {
		t.Fatalf("check = %+v", got)
	}
	if !reflect.DeepEqual(lastInput(h.sent("GetRole")), map[string]any{"RoleName": strings.ToLower(ssoRole)}) ||
		lastInput(h.sent("SimulatePrincipalPolicy"))["PolicySourceArn"] != ssoRoleARN {
		t.Fatal("the Identity Center role was not simulated")
	}
	h.repo.decisions[alice] = "implicitDeny"
	got = h.verify(t, h.adapter(), alice)
	if boolPtr(got.Person) != true || boolPtr(got.Access) != false || !reflect.DeepEqual(got.Reasons, []string{"이 IAM 주체는 저장소의 PR 조회·승인 권한이 없습니다."}) {
		t.Fatalf("check = %+v", got)
	}
}

func TestRejectsOrdinaryRoleSessionsIncludingARoleDisguisedByAnIdentityCenterName(t *testing.T) {
	h := newHarness(t)
	h.repo.decisions["arn:aws:iam::123456789012:role/team/reviewers"] = "allowed"
	ordinary := h.verify(t, h.adapter(), "arn:aws:sts::123456789012:assumed-role/reviewers/bob@example.com")
	if boolPtr(ordinary.Person) != false || ordinary.Access != nil || !strings.Contains(ordinary.Reasons[0], "IAM Identity Center가 발급하지 않은 역할 세션") {
		t.Fatalf("ordinary = %+v", ordinary)
	}
	// Whoever assumes an ordinary role picks the session name, so no provider call can make it one person.
	if h.assumedCount() != 0 || h.callCount() != 0 {
		t.Fatal("an ordinary session reached a provider")
	}
	// A role outside the Identity Center path is ordinary even when its name looks reserved.
	h.repo.roles["awsreservedsso_fake_1"] = role{"arn:aws:iam::123456789012:role/team/AWSReservedSSO_Fake_1", "/team/", "AWSReservedSSO_Fake_1"}
	h.repo.decisions["arn:aws:iam::123456789012:role/team/AWSReservedSSO_Fake_1"] = "allowed"
	disguised := h.verify(t, h.adapter(), "arn:aws:sts::123456789012:assumed-role/AWSReservedSSO_Fake_1/mallory")
	if boolPtr(disguised.Person) != false || disguised.Access != nil || len(h.sent("SimulatePrincipalPolicy")) != 0 {
		t.Fatalf("disguised = %+v", disguised)
	}
}

func TestRejectsPrincipalsOfAnotherAWSAccountWithoutSimulatingAnyPrincipal(t *testing.T) {
	h := newHarness(t)
	h.repo.decisions[ssoRoleARN] = "allowed"
	h.repo.decisions["arn:aws:iam::999999999999:user/mallory"] = "allowed"
	for _, foreign := range []string{"arn:aws:sts::999999999999:assumed-role/" + ssoRole + "/mallory", "arn:aws:iam::999999999999:user/mallory"} {
		got := h.verify(t, h.adapter(), foreign)
		if boolPtr(got.Access) != false || !reflect.DeepEqual(got.Reasons, []string{"저장소와 다른 AWS 계정의 IAM 주체는 이 저장소에 접근할 수 없어 리뷰어로 등록할 수 없습니다."}) {
			t.Fatalf("%s = %+v", foreign, got)
		}
	}
	if len(h.sent("GetRole")) != 0 || len(h.sent("GetUser")) != 0 || len(h.sent("SimulatePrincipalPolicy")) != 0 {
		t.Fatal("a foreign principal was looked up")
	}
}

func TestRejectsSharedIAMPrincipalsAndLeavesAccessUnknownWhenIAMCannotAnswer(t *testing.T) {
	h := newHarness(t)
	for _, shared := range []string{"arn:aws:iam::123456789012:role/reviewers", "arn:aws:iam::123456789012:root",
		"arn:aws:iam::123456789012:group/reviewers", "arn:aws:sts::123456789012:federated-user/bob"} {
		got := h.verify(t, h.adapter(), shared)
		if boolPtr(got.Person) != false || got.Access != nil {
			t.Fatalf("%s = %+v", shared, got)
		}
	}
	if h.assumedCount() != 0 {
		t.Fatal("a shared principal reached a provider")
	}
	_, err := h.adapter().VerifyReviewer(context.Background(), connection(), credential, "alice")
	wantCode(t, err, domain.InvalidInput)
	blocked := h.verify(t, h.adapter(testOrigin, testCodeBuild), alice)
	if blocked.Access != nil || !reflect.DeepEqual(blocked.Reasons, []string{"IAM 엔드포인트가 허용되지 않아 저장소 접근을 확인할 수 없습니다."}) {
		t.Fatalf("blocked = %+v", blocked)
	}
	h.repo.decisions[alice] = "allowed"
	for _, command := range []string{"GetUser", "SimulatePrincipalPolicy"} {
		h.repo.denied[command] = true
		got := h.verify(t, h.adapter(), alice)
		if got.Access != nil || !reflect.DeepEqual(got.Reasons, []string{"위임된 역할에 IAM 사용자·역할 조회 또는 정책 시뮬레이션 권한이 없어 접근을 확인할 수 없습니다."}) {
			t.Fatalf("%s denied = %+v", command, got)
		}
		delete(h.repo.denied, command)
	}
	h.repo.failing["SimulatePrincipalPolicy"] = true
	unclear := h.verify(t, h.adapter(), alice)
	if unclear.Access != nil || !reflect.DeepEqual(unclear.Reasons, []string{"저장소 접근을 확인하지 못했습니다."}) {
		t.Fatalf("unclear = %+v", unclear)
	}
	noDetail(t, unclear)
	delete(h.repo.failing, "SimulatePrincipalPolicy")
	nobody := h.verify(t, h.adapter(), "arn:aws:iam::123456789012:user/nobody")
	if boolPtr(nobody.Access) != false || !reflect.DeepEqual(nobody.Reasons, []string{"IAM 사용자를 찾을 수 없습니다."}) {
		t.Fatalf("nobody = %+v", nobody)
	}
}
