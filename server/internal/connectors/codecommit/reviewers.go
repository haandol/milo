package codecommit

import (
	"context"
	"errors"
	"regexp"
	"strings"

	"github.com/aws/aws-sdk-go-v2/aws"
	cc "github.com/aws/aws-sdk-go-v2/service/codecommit"
	"github.com/aws/aws-sdk-go-v2/service/iam"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// IAMOrigin is the global IAM endpoint; it answers reviewer access questions only when the operator allowed it.
const IAMOrigin = "https://iam.amazonaws.com"

var (
	iamUser         = regexp.MustCompile(`^arn:aws:iam::(\d{12}):user/(?:[\w+=,.@-]+/)*([\w+=,.@-]{1,64})$`)
	assumedRole     = regexp.MustCompile(`^arn:aws:sts::(\d{12}):assumed-role/([\w+=,.@-]{1,64})/([\w+=,.@-]{2,64})$`)
	sharedPrincipal = regexp.MustCompile(`^arn:aws:(?:iam::\d{12}:(?:root|role/.+|group/.+)|sts::\d{12}:federated-user/.+)$`)
	repositoryArn   = regexp.MustCompile(`^arn:aws:codecommit:[a-z0-9-]+:(\d{12}):`)
	roleNameChars   = regexp.MustCompile(`^[\w+=,.@-]+$`)
)

// identityCenterPath is the reserved path IAM Identity Center creates its permission-set roles under; the
// path IAM reports for the role is the deciding evidence.
const identityCenterPath = "/aws-reserved/sso.amazonaws.com/"

// identityCenterPrefix starts every Identity Center role name; IAM names ignore ASCII case.
const identityCenterPrefix = "AWSReservedSSO_"

// identityCenterRole reports a role name of IAM Identity Center's form, the prefix in any ASCII case.
func identityCenterRole(name string) bool {
	if len(name) <= len(identityCenterPrefix) {
		return false
	}
	for i := 0; i < len(identityCenterPrefix); i++ {
		a, b := name[i], identityCenterPrefix[i]
		if a >= 'A' && a <= 'Z' {
			a += 'a' - 'A'
		}
		if b >= 'A' && b <= 'Z' {
			b += 'a' - 'A'
		}
		if a != b {
			return false
		}
	}
	return roleNameChars.MatchString(name[len(identityCenterPrefix):])
}

var missingPrincipal = []string{"NoSuchEntity", "NoSuchEntityException"}

// reviewActions are what reviewer access means: reading and approving pull requests in this repository.
var reviewActions = []string{"codecommit:GetPullRequest", "codecommit:UpdatePullRequestApprovalState"}

const ordinarySession = "IAM Identity Center가 발급하지 않은 역할 세션은 역할을 맡는 사람이 세션 이름을 정할 수 있어 리뷰어로 등록할 수 없습니다."

// verifyReviewer accepts an IAM user or an IAM Identity Center session in the repository's own AWS account
// as a CodeCommit reviewer. Whoever assumes an ordinary role chooses its session name, so such sessions do not
// name one person; bare roles, groups, federated users and the account root are shared. All of those, and
// principals of any other account (CodeCommit has no resource policies), are rejected. The identity is the
// canonical ARN IAM returns. Access is IAM's own policy simulation of reading and approving pull requests on
// this repository; organization policies outside that simulation can still deny later, which only leaves
// approvals missing. Read-only.
func verifyReviewer(ctx context.Context, connection source.Target, identity string, open opener) (*source.ReviewerCheck, error) {
	value := jsjson.Trim(identity)
	answer := func(person, access *bool, reason string) *source.ReviewerCheck {
		return &source.ReviewerCheck{Identity: value, DisplayName: value, Person: person, Access: access, Reasons: []string{reason}}
	}
	if sharedPrincipal.MatchString(value) {
		return answer(source.Ptr(false), nil, "역할·그룹·루트·페더레이션 사용자처럼 한 사람을 식별하지 않는 IAM 주체는 리뷰어로 등록할 수 없습니다."), nil
	}
	user := iamUser.FindStringSubmatch(value)
	roleSession := assumedRole.FindStringSubmatch(value)
	if user == nil && roleSession == nil {
		return nil, domain.NewError(domain.InvalidInput)
	}
	if roleSession != nil && !identityCenterRole(roleSession[2]) {
		return answer(source.Ptr(false), nil, ordinarySession), nil
	}
	userPerson := func() *bool {
		if user != nil {
			return source.Ptr(true)
		}
		return nil
	}
	var result *source.ReviewerCheck
	err := open(ctx, func(ctx context.Context, s *session) error {
		repo, _, err := read(ctx, func(ctx context.Context) (*cc.GetRepositoryOutput, error) {
			return s.codecommit.GetRepository(ctx, &cc.GetRepositoryInput{RepositoryName: aws.String(connection.Repository)})
		})
		if err != nil {
			return err
		}
		arn := ""
		if repo.RepositoryMetadata != nil {
			arn = aws.ToString(repo.RepositoryMetadata.Arn)
		}
		accountMatch := repositoryArn.FindStringSubmatch(arn)
		if accountMatch == nil {
			return domain.NewError(domain.ProviderUnavailable)
		}
		account := accountMatch[1]
		principalAccount := ""
		if user != nil {
			principalAccount = user[1]
		} else {
			principalAccount = roleSession[1]
		}
		if principalAccount != account {
			result = answer(userPerson(), source.Ptr(false), "저장소와 다른 AWS 계정의 IAM 주체는 이 저장소에 접근할 수 없어 리뷰어로 등록할 수 없습니다.")
			return nil
		}
		client := s.iam()
		if client == nil {
			result = answer(userPerson(), nil, "IAM 엔드포인트가 허용되지 않아 저장소 접근을 확인할 수 없습니다.")
			return nil
		}
		checked, err := simulate(ctx, client, user, roleSession, account, arn, answer)
		if err != nil {
			var public *domain.Error
			isDenied := errors.As(err, &public) && public.Code == domain.ProviderDenied
			reason := "저장소 접근을 확인하지 못했습니다."
			if isDenied {
				reason = "위임된 역할에 IAM 사용자·역할 조회 또는 정책 시뮬레이션 권한이 없어 접근을 확인할 수 없습니다."
			}
			result = answer(userPerson(), nil, reason)
			return nil
		}
		result = checked
		return nil
	})
	if err != nil {
		return nil, err
	}
	return result, nil
}

func simulate(ctx context.Context, client *iam.Client, user, roleSession []string, account, repositoryARN string,
	answer func(person, access *bool, reason string) *source.ReviewerCheck) (*source.ReviewerCheck, error) {
	var canonical, policySource string
	if user != nil {
		found, ok, err := read(ctx, func(ctx context.Context) (*iam.GetUserOutput, error) {
			return client.GetUser(ctx, &iam.GetUserInput{UserName: aws.String(user[2])})
		}, missingPrincipal...)
		if err != nil {
			return nil, err
		}
		arn := ""
		if ok && found.User != nil {
			arn = aws.ToString(found.User.Arn)
		}
		if arn == "" {
			return answer(nil, source.Ptr(false), "IAM 사용자를 찾을 수 없습니다."), nil
		}
		if m := iamUser.FindStringSubmatch(arn); m == nil || m[1] != account {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		canonical, policySource = arn, arn
	} else {
		found, ok, err := read(ctx, func(ctx context.Context) (*iam.GetRoleOutput, error) {
			return client.GetRole(ctx, &iam.GetRoleInput{RoleName: aws.String(roleSession[2])})
		}, missingPrincipal...)
		if err != nil {
			return nil, err
		}
		if !ok || found.Role == nil || aws.ToString(found.Role.Arn) == "" {
			return answer(nil, source.Ptr(false), "IAM 역할을 찾을 수 없습니다."), nil
		}
		role := found.Role
		if !strings.HasPrefix(*role.Arn, "arn:aws:iam::"+account+":role/") {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		if !strings.HasPrefix(aws.ToString(role.Path), identityCenterPath) || !identityCenterRole(aws.ToString(role.RoleName)) {
			return answer(source.Ptr(false), nil, ordinarySession), nil
		}
		canonical = "arn:aws:sts::" + account + ":assumed-role/" + aws.ToString(role.RoleName) + "/" + roleSession[3]
		policySource = *role.Arn
	}
	simulated, ok, err := read(ctx, func(ctx context.Context) (*iam.SimulatePrincipalPolicyOutput, error) {
		return client.SimulatePrincipalPolicy(ctx, &iam.SimulatePrincipalPolicyInput{
			PolicySourceArn: aws.String(policySource),
			ActionNames:     reviewActions,
			ResourceArns:    []string{repositoryARN},
		})
	}, missingPrincipal...)
	if err != nil {
		return nil, err
	}
	if !ok {
		return answer(nil, source.Ptr(false), "IAM 주체를 찾을 수 없습니다."), nil
	}
	var access *bool
	if len(simulated.EvaluationResults) == len(reviewActions) {
		all := true
		for _, entry := range simulated.EvaluationResults {
			if entry.EvalDecision != "allowed" {
				all = false
			}
		}
		access = &all
	}
	check := &source.ReviewerCheck{Identity: canonical, DisplayName: canonical, Person: source.Ptr(true), Access: access, Reasons: []string{}}
	switch {
	case access == nil:
		check.Reasons = []string{"저장소 접근 시뮬레이션 결과를 확인하지 못했습니다."}
	case !*access:
		check.Reasons = []string{"이 IAM 주체는 저장소의 PR 조회·승인 권한이 없습니다."}
	}
	return check, nil
}
