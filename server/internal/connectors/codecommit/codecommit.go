// Package codecommit is the AWS CodeCommit source adapter. The API and the control steps assume the
// connection's configured role for each operation; no long-lived key is stored, and no SDK client retries, so
// an ambiguous mutation is only read back. CodeCommit has no pull request labels or commit statuses: tiers are
// shown as comments, and CI is the result of administrator-registered CodeBuild projects for the exact source
// commit.
package codecommit

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"math"
	"net/url"
	"regexp"
	"slices"
	"sort"
	"strings"
	"sync"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/service/codebuild"
	cc "github.com/aws/aws-sdk-go-v2/service/codecommit"
	"github.com/aws/aws-sdk-go-v2/service/codecommit/types"
	"github.com/aws/aws-sdk-go-v2/service/iam"
	"github.com/aws/aws-sdk-go-v2/service/sts"

	"github.com/haandol/milo/server/internal/connectors/linediff"
	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/domain/reviewtier"
	"github.com/haandol/milo/server/internal/domain/sourceproviders"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

const (
	maxFileBytes = 2 * 1024 * 1024
	// blobReads is how many blob reads of one snapshot are in flight at a time.
	blobReads      = 8
	maxPages       = 1000
	sessionSeconds = 900
	draftPrefix    = "Draft: "
	// tierRule is Milo's own approval rule; every other rule on a pull request is left as it is.
	tierRule = "milo-review-tier"
	// maxReviewCommits is how many human commits Milo walks back from a head; a longer history cannot be
	// attributed and blocks Milo's merge.
	maxReviewCommits = 100
	maxTitle         = 150
	maxDescription   = 10_240
)

var (
	zero = strings.Repeat("0", 40)
	// otherZero is a second commit id that cannot exist, for probes refused when both commits are the same.
	otherZero = strings.Repeat("0", 39) + "1"
	probeRule = string(jsjson.MustStringify(jsjson.Obj(
		"Version", "2018-11-08",
		"Statements", []any{jsjson.Obj("Type", "Approvers", "NumberOfApprovalsNeeded", 1)},
	)))
	errStartBuild = errors.New("codecommit: CodeBuild did not start the build")
)

// Delegation is the role a CodeCommit credential names for Milo to assume.
type Delegation struct {
	RoleARN    string
	ExternalID string
}

// ParseDelegation reads a credential token: a JSON object with a roleArn (at most 2048 UTF-16 code units, an
// IAM role ARN) and an optional externalId, and nothing else.
func ParseDelegation(token string) (Delegation, bool) {
	parsed, err := jsjson.Parse(token)
	if err != nil {
		return Delegation{}, false
	}
	object, ok := parsed.(*jsjson.Object)
	if !ok || object == nil {
		return Delegation{}, false
	}
	for _, key := range object.Keys() {
		if key != "roleArn" && key != "externalId" {
			return Delegation{}, false
		}
	}
	role, ok := object.String("roleArn")
	if !ok || jsjson.Length(role) > 2048 || !sourceproviders.RoleARN.MatchString(role) {
		return Delegation{}, false
	}
	delegation := Delegation{RoleARN: role}
	if object.Has("externalId") {
		external, ok := object.String("externalId")
		if !ok || !sourceproviders.ExternalID.MatchString(external) {
			return Delegation{}, false
		}
		delegation.ExternalID = external
	}
	return delegation, true
}

var (
	roleOf    = regexp.MustCompile(`^arn:aws:iam::(\d{12}):role/(?:.*/)?([^/]+)$`)
	sessionOf = regexp.MustCompile(`^arn:aws:sts::(\d{12}):assumed-role/([^/]+)/milo-source$`)
)

// miloAuthor reports whether an author ARN is the role session Milo assumes with this credential's delegation.
func miloAuthor(credential source.Credential, authorARN *string) bool {
	if authorARN == nil || *authorARN == "" {
		return false
	}
	delegation, ok := ParseDelegation(credential.Token)
	if !ok {
		return false
	}
	role := roleOf.FindStringSubmatch(delegation.RoleARN)
	session := sessionOf.FindStringSubmatch(*authorARN)
	return role != nil && session != nil && role[1] == session[1] && role[2] == session[2]
}

type ruleStatement struct {
	required int
	members  []string
}

// approvalRule is the approvers statement of an approval rule of Milo's form; nil for any other content.
func approvalRule(content string) *ruleStatement {
	parsed, err := jsjson.Parse(content)
	if err != nil {
		return nil
	}
	object, ok := parsed.(*jsjson.Object)
	if !ok {
		return nil
	}
	value, _ := object.Get("Statements")
	statements, ok := value.([]any)
	if !ok || len(statements) != 1 {
		return nil
	}
	statement, ok := statements[0].(*jsjson.Object)
	if !ok {
		return nil
	}
	kind, _ := statement.String("Type")
	needed, ok := statement.Number("NumberOfApprovalsNeeded")
	if kind != "Approvers" || !ok || math.IsInf(needed, 0) || needed != math.Trunc(needed) {
		return nil
	}
	members := []string{}
	if pool, present := statement.Get("ApprovalPoolMembers"); present && pool != nil {
		list, ok := pool.([]any)
		if !ok {
			return nil
		}
		for _, member := range list {
			members = append(members, js.String(member))
		}
	}
	return &ruleStatement{required: int(needed), members: members}
}

var leadingSlashes = regexp.MustCompile(`^/+`)

// relative is a provider path without its leading slashes, as a relative repository path.
func relative(value *string) (string, error) {
	if value == nil || *value == "" {
		return "", domain.NewError(domain.ProviderUnavailable)
	}
	path := leadingSlashes.ReplaceAllString(*value, "")
	if err := source.CheckPath(path); err != nil {
		return "", err
	}
	return path, nil
}

func reference(value *string) (string, error) {
	if value == nil || *value == "" {
		return "", domain.NewError(domain.ProviderUnavailable)
	}
	return strings.TrimPrefix(*value, "refs/heads/"), nil
}

func commit(value *string) (string, error) {
	if value == nil || !commitID.MatchString(*value) {
		return "", domain.NewError(domain.ProviderUnavailable)
	}
	return *value, nil
}

// Source is the AWS CodeCommit adapter.
type Source struct {
	allowedOrigins []string
	// HTTPClient sends every AWS request (STS, CodeCommit, CodeBuild, IAM); nil uses the SDK's default.
	HTTPClient aws.HTTPClient
	// Credentials are Milo's own credentials, with which it assumes a connection's role; nil loads the default
	// credential chain.
	Credentials aws.CredentialsProvider

	once     sync.Once
	base     aws.CredentialsProvider
	baseFail error

	// stsClients are the STS clients by region, built once so later role sessions reuse their connections.
	stsMu      sync.Mutex
	stsClients map[string]*sts.Client
}

// stsClient is the region's STS client, which assumes connection roles with Milo's own credentials.
func (a *Source) stsClient(region string, base aws.CredentialsProvider) *sts.Client {
	a.stsMu.Lock()
	defer a.stsMu.Unlock()
	if client, ok := a.stsClients[region]; ok {
		return client
	}
	if a.stsClients == nil {
		a.stsClients = map[string]*sts.Client{}
	}
	client := sts.New(sts.Options{Region: region, Credentials: base, Retryer: aws.NopRetryer{}, HTTPClient: a.HTTPClient, APIOptions: sentByRead})
	a.stsClients[region] = client
	return client
}

var _ source.Port = (*Source)(nil)

// New returns the adapter for the allowed origins: a connection's CodeCommit origin, and the CodeBuild and
// IAM endpoints Milo may reach.
func New(allowedOrigins []string) *Source {
	return &Source{allowedOrigins: slices.Clone(allowedOrigins)}
}

func (a *Source) region(origin string) (string, error) {
	match := sourceproviders.CodeCommitOrigin.FindStringSubmatch(origin)
	if match == nil || !slices.Contains(a.allowedOrigins, origin) {
		return "", domain.NewError(domain.InvalidInput)
	}
	return match[1], nil
}

func (a *Source) baseCredentials(ctx context.Context) (aws.CredentialsProvider, error) {
	if a.Credentials != nil {
		return a.Credentials, nil
	}
	a.once.Do(func() {
		cfg, err := config.LoadDefaultConfig(ctx)
		a.base, a.baseFail = cfg.Credentials, err
	})
	return a.base, a.baseFail
}

// session holds the clients of one delegated role session.
type session struct {
	codecommit *cc.Client
	codebuild  func() *codebuild.Client
	iam        func() *iam.Client
}

type opener func(ctx context.Context, operation func(ctx context.Context, s *session) error) error

// open assumes the connection's role and runs operation on the clients of that session. CodeBuild and IAM
// clients exist only for endpoints the operator allowed.
func (a *Source) open(ctx context.Context, connection source.Target, credential source.Credential, operation func(ctx context.Context, s *session) error) error {
	if connection.Provider != cstore.Codecommit || !repositoryName.MatchString(connection.Repository) {
		return domain.NewError(domain.InvalidInput)
	}
	region, err := a.region(connection.Origin)
	if err != nil {
		return err
	}
	delegation, ok := ParseDelegation(credential.Token)
	if !ok {
		return domain.NewError(domain.NotReady)
	}
	base, err := a.baseCredentials(ctx)
	if err != nil {
		return failure(err, false)
	}
	stsClient := a.stsClient(region, base)
	input := &sts.AssumeRoleInput{
		RoleArn:         aws.String(delegation.RoleARN),
		RoleSessionName: aws.String("milo-source"),
		DurationSeconds: aws.Int32(sessionSeconds),
	}
	if delegation.ExternalID != "" {
		input.ExternalId = aws.String(delegation.ExternalID)
	}
	assumed, err := timed(ctx, func(ctx context.Context) (*sts.AssumeRoleOutput, error) {
		return stsClient.AssumeRole(ctx, input)
	})
	if err != nil {
		return failure(err, false)
	}
	supplied := assumed.Credentials
	if supplied == nil || aws.ToString(supplied.AccessKeyId) == "" || aws.ToString(supplied.SecretAccessKey) == "" || aws.ToString(supplied.SessionToken) == "" {
		return domain.NewError(domain.ProviderUnavailable)
	}
	keys := aws.Credentials{
		AccessKeyID:     *supplied.AccessKeyId,
		SecretAccessKey: *supplied.SecretAccessKey,
		SessionToken:    *supplied.SessionToken,
		Source:          "milo-source",
	}
	if supplied.Expiration != nil {
		keys.CanExpire, keys.Expires = true, *supplied.Expiration
	}
	credentials := aws.CredentialsProviderFunc(func(context.Context) (aws.Credentials, error) { return keys, nil })
	s := &session{codecommit: cc.New(cc.Options{
		Region: region, BaseEndpoint: aws.String(connection.Origin), Retryer: aws.NopRetryer{},
		Credentials: credentials, HTTPClient: a.HTTPClient, APIOptions: sentByRead,
	})}
	codebuildOrigin := "https://codebuild." + region + ".amazonaws.com"
	var buildOnce, iamOnce sync.Once
	var buildClient *codebuild.Client
	var iamClient *iam.Client
	s.codebuild = func() *codebuild.Client {
		buildOnce.Do(func() {
			if slices.Contains(a.allowedOrigins, codebuildOrigin) {
				buildClient = codebuild.New(codebuild.Options{
					Region: region, BaseEndpoint: aws.String(codebuildOrigin), Retryer: aws.NopRetryer{},
					Credentials: credentials, HTTPClient: a.HTTPClient, APIOptions: sentByRead,
				})
			}
		})
		return buildClient
	}
	s.iam = func() *iam.Client {
		iamOnce.Do(func() {
			if slices.Contains(a.allowedOrigins, IAMOrigin) {
				iamClient = iam.New(iam.Options{
					Region: "us-east-1", BaseEndpoint: aws.String(IAMOrigin), Retryer: aws.NopRetryer{},
					Credentials: credentials, HTTPClient: a.HTTPClient, APIOptions: sentByRead,
				})
			}
		})
		return iamClient
	}
	return operation(ctx, s)
}

var repositoryName = regexp.MustCompile(`^[\w.-]{1,100}$`)

func (a *Source) bound(connection source.Target, credential source.Credential) opener {
	return func(ctx context.Context, operation func(ctx context.Context, s *session) error) error {
		return a.open(ctx, connection, credential, operation)
	}
}

func target(connection cstore.SourceConnection) source.Target {
	return source.Target{SourceConnection: connection}
}

// write rechecks authority immediately before transmission and sends the write exactly once.
func write[T any](ctx context.Context, authorize source.Authorize, call func(context.Context) (T, error)) (T, error) {
	var zero T
	if err := authorize(ctx); err != nil {
		return zero, err
	}
	value, err := timed(ctx, call)
	if err != nil {
		return zero, failure(err, true)
	}
	return value, nil
}

// authorized sends a write that cannot succeed (a nonexistent commit or pull request, or identical
// references), which reveals whether IAM authorizes the action without changing the repository. A denial is
// false, one of the expected refusals true, and any other outcome unknown (nil).
func authorized[T any](ctx context.Context, call func(context.Context) (T, error), expected ...string) *bool {
	_, err := timed(ctx, call)
	if err == nil {
		return nil
	}
	name := errorName(err)
	if slices.Contains(denied, name) {
		return source.Ptr(false)
	}
	if name != "" && slices.Contains(expected, name) {
		return source.Ptr(true)
	}
	return nil
}

func (s *session) branchHead(ctx context.Context, repository, branch string) (*string, error) {
	result, found, err := read(ctx, func(ctx context.Context) (*cc.GetBranchOutput, error) {
		return s.codecommit.GetBranch(ctx, &cc.GetBranchInput{RepositoryName: aws.String(repository), BranchName: aws.String(branch)})
	}, "BranchDoesNotExistException")
	if err != nil || !found {
		return nil, err
	}
	var id *string
	if result.Branch != nil {
		id = result.Branch.CommitId
	}
	head, err := commit(id)
	if err != nil {
		return nil, err
	}
	return &head, nil
}

// contains reports whether ancestor is in the history of head, so a fast-forward from it to head is possible.
func (s *session) contains(ctx context.Context, repository, head, ancestor string) (bool, error) {
	result, _, err := read(ctx, func(ctx context.Context) (*cc.GetMergeConflictsOutput, error) {
		return s.codecommit.GetMergeConflicts(ctx, &cc.GetMergeConflictsInput{
			RepositoryName: aws.String(repository), DestinationCommitSpecifier: aws.String(ancestor),
			SourceCommitSpecifier: aws.String(head), MergeOption: types.MergeOptionTypeEnumFastForwardMerge,
		})
	})
	if err != nil {
		return false, err
	}
	return result.Mergeable, nil
}

func newUUID() string {
	var b [16]byte
	_, _ = rand.Read(b[:])
	b[6] = b[6]&0x0f | 0x40
	b[8] = b[8]&0x3f | 0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:])
}

func tristate(results []*bool) *bool {
	all := true
	for _, r := range results {
		if r != nil && !*r {
			return source.Ptr(false)
		}
		if r == nil {
			all = false
		}
	}
	if all {
		return source.Ptr(true)
	}
	return nil
}

func isTrue(b *bool) bool  { return b != nil && *b }
func isFalse(b *bool) bool { return b != nil && !*b }

func (a *Source) inspect(ctx context.Context, s *session, connection source.Target) (*source.ProbeResult, error) {
	repositoryName := connection.Repository
	repo, found, err := read(ctx, func(ctx context.Context) (*cc.GetRepositoryOutput, error) {
		return s.codecommit.GetRepository(ctx, &cc.GetRepositoryInput{RepositoryName: aws.String(repositoryName)})
	}, "RepositoryDoesNotExistException")
	if err != nil {
		return nil, err
	}
	if !found {
		return nil, domain.NewError(domain.NotFound)
	}
	metadata := repo.RepositoryMetadata
	if metadata == nil || aws.ToString(metadata.RepositoryId) == "" || aws.ToString(metadata.RepositoryName) != repositoryName || aws.ToString(metadata.CloneUrlHttp) == "" {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	head, err := s.branchHead(ctx, repositoryName, connection.Branch)
	if err != nil {
		return nil, err
	}
	if head == nil {
		return nil, domain.NewError(domain.NotReady)
	}
	branchSHA := *head
	var readable *bool
	root, _, err := read(ctx, func(ctx context.Context) (*cc.GetFolderOutput, error) {
		return s.codecommit.GetFolder(ctx, &cc.GetFolderInput{RepositoryName: aws.String(repositoryName), CommitSpecifier: aws.String(branchSHA), FolderPath: aws.String("/")})
	})
	if err == nil {
		if aws.ToString(root.CommitId) == branchSHA {
			readable = source.Ptr(true)
		}
	} else {
		var public *domain.Error
		if errors.As(err, &public) && public.Code == domain.ProviderDenied {
			readable = source.Ptr(false)
		}
	}
	c := s.codecommit
	// The write probes name a work branch that does not exist, never the base branch: the delegation role refuses
	// any ref write outside Milo's work branches, so a probe on the base would read as no publish permission.
	permissions := []*bool{
		authorized(ctx, func(ctx context.Context) (*cc.CreateBranchOutput, error) {
			return c.CreateBranch(ctx, &cc.CreateBranchInput{RepositoryName: aws.String(repositoryName), BranchName: aws.String("milo/probe-" + newUUID()), CommitId: aws.String(zero)})
		}, "CommitDoesNotExistException"),
		authorized(ctx, func(ctx context.Context) (*cc.CreateCommitOutput, error) {
			return c.CreateCommit(ctx, &cc.CreateCommitInput{
				RepositoryName: aws.String(repositoryName), BranchName: aws.String("milo/probe-" + newUUID()), ParentCommitId: aws.String(zero),
				DeleteFiles: []types.DeleteFileEntry{{FilePath: aws.String(".milo-probe-" + newUUID())}},
			})
		}, "ParentCommitDoesNotExistException", "ParentCommitIdOutdatedException", "FileDoesNotExistException", "BranchDoesNotExistException"),
		authorized(ctx, func(ctx context.Context) (*cc.CreatePullRequestOutput, error) {
			return c.CreatePullRequest(ctx, &cc.CreatePullRequestInput{
				Title:   aws.String("Milo capability probe"),
				Targets: []types.Target{{RepositoryName: aws.String(repositoryName), SourceReference: aws.String(connection.Branch), DestinationReference: aws.String(connection.Branch)}},
			})
		}, "SourceAndDestinationAreSameException"),
	}
	publish := tristate(permissions)
	mergePermission := authorized(ctx, func(ctx context.Context) (*cc.MergePullRequestByFastForwardOutput, error) {
		return c.MergePullRequestByFastForward(ctx, &cc.MergePullRequestByFastForwardInput{PullRequestId: aws.String("0"), RepositoryName: aws.String(repositoryName), SourceCommitId: aws.String(zero)})
	}, "PullRequestDoesNotExistException", "TipOfSourceReferenceIsDifferentException")
	missing := "PullRequestDoesNotExistException"
	reviewPermissions := []*bool{
		authorized(ctx, func(ctx context.Context) (*cc.CreatePullRequestApprovalRuleOutput, error) {
			return c.CreatePullRequestApprovalRule(ctx, &cc.CreatePullRequestApprovalRuleInput{PullRequestId: aws.String("0"), ApprovalRuleName: aws.String("milo-probe"), ApprovalRuleContent: aws.String(probeRule)})
		}, missing),
		authorized(ctx, func(ctx context.Context) (*cc.UpdatePullRequestApprovalRuleContentOutput, error) {
			return c.UpdatePullRequestApprovalRuleContent(ctx, &cc.UpdatePullRequestApprovalRuleContentInput{PullRequestId: aws.String("0"), ApprovalRuleName: aws.String("milo-probe"), NewRuleContent: aws.String(probeRule)})
		}, missing),
		authorized(ctx, func(ctx context.Context) (*cc.DeletePullRequestApprovalRuleOutput, error) {
			return c.DeletePullRequestApprovalRule(ctx, &cc.DeletePullRequestApprovalRuleInput{PullRequestId: aws.String("0"), ApprovalRuleName: aws.String("milo-probe")})
		}, missing),
		authorized(ctx, func(ctx context.Context) (*cc.GetPullRequestApprovalStatesOutput, error) {
			return c.GetPullRequestApprovalStates(ctx, &cc.GetPullRequestApprovalStatesInput{PullRequestId: aws.String("0"), RevisionId: aws.String(zero)})
		}, missing),
		// Distinct commits keep the provider from refusing identical ones before naming the missing request.
		authorized(ctx, func(ctx context.Context) (*cc.PostCommentForPullRequestOutput, error) {
			return c.PostCommentForPullRequest(ctx, &cc.PostCommentForPullRequestInput{
				PullRequestId: aws.String("0"), RepositoryName: aws.String(repositoryName),
				BeforeCommitId: aws.String(zero), AfterCommitId: aws.String(otherZero), Content: aws.String("Milo capability probe"),
			})
		}, missing),
	}
	review := tristate(reviewPermissions)
	reasons := []string{"CodeCommit은 PR 라벨을 지원하지 않아 리뷰 등급을 PR 코멘트로만 표시합니다."}
	checks := ciAccess(ctx, s, connection.RequiredCI, &reasons)
	if !isTrue(readable) {
		if isFalse(readable) {
			reasons = append(reasons, "위임된 역할에 코드 읽기 권한이 없습니다.")
		} else {
			reasons = append(reasons, "코드 읽기 권한을 확인하지 못했습니다.")
		}
	}
	if !isTrue(publish) {
		if isFalse(publish) {
			reasons = append(reasons, "위임된 역할에 브랜치·커밋·PR 작성 권한이 없습니다.")
		} else {
			reasons = append(reasons, "PR 작성 권한을 조회로 확인하지 못했습니다.")
		}
	}
	if !isTrue(review) {
		if isFalse(review) {
			reasons = append(reasons, "위임된 역할에 승인 규칙 관리·승인 상태 조회·코멘트 권한이 없습니다.")
		} else {
			reasons = append(reasons, "승인 규칙 관리·승인 상태 조회·코멘트 권한을 조회로 확인하지 못했습니다.")
		}
	}
	if !isTrue(mergePermission) {
		if isFalse(mergePermission) {
			reasons = append(reasons, "위임된 역할에 PR fast-forward 병합 권한이 없습니다.")
		} else {
			reasons = append(reasons, "PR fast-forward 병합 권한을 조회로 확인하지 못했습니다.")
		}
	} else if !isTrue(checks) {
		reasons = append(reasons, "병합 권한은 확인했지만 필수 CodeBuild 결과를 확인할 수 없어 조건부 병합을 사용하지 않습니다.")
	}
	// Fast-forward merges exactly the commit whose CodeBuild result was read, so both must be confirmed; a
	// refusal of either refutes merging, and any other answer leaves it unverified.
	var merge *bool
	switch {
	case isTrue(mergePermission) && isTrue(checks):
		merge = source.Ptr(true)
	case isFalse(mergePermission) || isFalse(checks):
		merge = source.Ptr(false)
	}
	capabilities := cstore.Capabilities{Read: readable, Publish: publish, Checks: checks, Merge: merge, Reasons: reasons}
	if review == nil {
		capabilities.Review = schemaset.Null[bool]()
	} else {
		capabilities.Review = schemaset.Of(*review)
	}
	if isTrue(merge) {
		capabilities.MergeStrategy = source.Ptr(cstore.CapabilitiesMergeStrategy("fast-forward"))
	}
	cloneURL, err := values.ProviderURL(*metadata.CloneUrlHttp)
	if err != nil {
		return nil, err
	}
	return &source.ProbeResult{
		RepositoryID:   "codecommit:" + connection.Origin + ":" + *metadata.RepositoryId,
		Repository:     *metadata.RepositoryName,
		BranchSHA:      branchSHA,
		CloneURL:       cloneURL,
		Capabilities:   capabilities,
		EnforcedChecks: []string{},
	}, nil
}

// Probe establishes each capability of the connection from CodeCommit's own answers to writes that cannot
// succeed, and CI from the registered CodeBuild projects.
func (a *Source) Probe(ctx context.Context, connection source.Target, credential source.Credential) (*source.ProbeResult, error) {
	var result *source.ProbeResult
	err := a.open(ctx, connection, credential, func(ctx context.Context, s *session) error {
		var err error
		result, err = a.inspect(ctx, s, connection)
		return err
	})
	return result, err
}

type pendingBlob struct {
	path       string
	blobID     string
	executable bool
}

// Snapshot lists every file of the commit, folder by folder; a missing listing is never treated as an empty
// folder. Sensitive files, links and submodules carry no content, and a file over the per-file limit is listed
// without content and with its reason. Blobs are read a batch at a time in path order. The snapshot then fits
// source.SnapshotMaxBytes as source.FitSnapshot leaves binary content out, largest first, so which files keep
// their content is deterministic; a commit whose text alone does not fit is domain.SnapshotTooLarge.
func (a *Source) Snapshot(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, sha string) (*runtime.RuntimeSnapshot, error) {
	if !commitID.MatchString(sha) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	var snapshot *runtime.RuntimeSnapshot
	err := a.open(ctx, target(connection), credential, func(ctx context.Context, s *session) error {
		files := []runtime.RuntimeSnapshotFile{}
		folders := []string{"/"}
		visited := map[string]bool{}
		var pending []pendingBlob
		for len(folders) > 0 {
			folderPath := folders[0]
			folders = folders[1:]
			if visited[folderPath] {
				return domain.NewError(domain.ProviderUnavailable)
			}
			visited[folderPath] = true
			folder, _, err := read(ctx, func(ctx context.Context) (*cc.GetFolderOutput, error) {
				return s.codecommit.GetFolder(ctx, &cc.GetFolderInput{RepositoryName: aws.String(connection.Repository), CommitSpecifier: aws.String(sha), FolderPath: aws.String(folderPath)})
			})
			if err != nil {
				return err
			}
			if aws.ToString(folder.CommitId) != sha {
				return domain.NewError(domain.ProviderUnavailable)
			}
			for _, sub := range folder.SubFolders {
				path, err := relative(sub.AbsolutePath)
				if err != nil {
					return err
				}
				folders = append(folders, "/"+path)
			}
			type link struct {
				path   *string
				blobID *string
				kind   runtime.RuntimeSnapshotFileKind
			}
			var links []link
			for _, entry := range folder.SymbolicLinks {
				links = append(links, link{entry.AbsolutePath, entry.BlobId, runtime.Symlink})
			}
			for _, entry := range folder.SubModules {
				links = append(links, link{entry.AbsolutePath, entry.CommitId, runtime.Submodule})
			}
			for _, entry := range links {
				path, err := relative(entry.path)
				if err != nil {
					return err
				}
				if aws.ToString(entry.blobID) == "" {
					return domain.NewError(domain.ProviderUnavailable)
				}
				reason := source.LinkReason
				if domain.IsSensitivePath(path) {
					reason = source.SensitiveReason
				}
				files = append(files, runtime.RuntimeSnapshotFile{Path: path, Digest: *entry.blobID, Encoding: runtime.Utf8, Kind: entry.kind, Reason: &reason})
			}
			for _, file := range folder.Files {
				path, err := relative(file.AbsolutePath)
				if err != nil {
					return err
				}
				if aws.ToString(file.BlobId) == "" {
					return domain.NewError(domain.ProviderUnavailable)
				}
				if domain.IsSensitivePath(path) {
					reason := source.SensitiveReason
					files = append(files, runtime.RuntimeSnapshotFile{Path: path, Digest: *file.BlobId, Encoding: runtime.Utf8, Kind: runtime.RuntimeSnapshotFileKindText, Reason: &reason})
					continue
				}
				pending = append(pending, pendingBlob{path: path, blobID: *file.BlobId, executable: file.FileMode == types.FileModeTypeEnumExecutable})
			}
		}
		sort.SliceStable(pending, func(i, j int) bool { return js.CompareUTF16(pending[i].path, pending[j].path) < 0 })
		var size source.SnapshotSize
		for start := 0; start < len(pending); start += blobReads {
			batch := pending[start:min(start+blobReads, len(pending))]
			contents := make([][]byte, len(batch))
			sizes := make([]int, len(batch))
			errs := make([]error, len(batch))
			var wg sync.WaitGroup
			var first sync.Once
			var firstErr error
			for index, file := range batch {
				wg.Add(1)
				go func() {
					defer wg.Done()
					content, err := s.blob(ctx, connection.Repository, &file.blobID)
					if err != nil {
						errs[index] = err
						first.Do(func() { firstErr = err })
						return
					}
					// Content over the per-file limit is never kept; only its size decides the reason.
					if len(content) > maxFileBytes {
						sizes[index] = len(content)
						return
					}
					contents[index] = content
				}()
			}
			wg.Wait()
			if firstErr != nil {
				return firstErr
			}
			for index, file := range batch {
				// Every tracked file stays listed; one too large for the per-file limit keeps no content.
				if sizes[index] > 0 {
					reason := source.FileTooLargeReason
					files = append(files, runtime.RuntimeSnapshotFile{Path: file.path, Digest: file.blobID, Encoding: runtime.Utf8, Kind: runtime.RuntimeSnapshotFileKindText, Reason: &reason})
				} else {
					files = append(files, source.SnapshotFile(file.path, contents[index], file.executable))
				}
				// A commit whose text alone is past the snapshot limit is refused before the rest is read.
				if err := size.Add(&files[len(files)-1]); err != nil {
					return err
				}
			}
		}
		sort.SliceStable(files, func(i, j int) bool { return js.CompareUTF16(files[i].Path, files[j].Path) < 0 })
		// The snapshot fits its limit by leaving binary content out, largest first; text alone past it is refused.
		if err := source.FitSnapshot(files); err != nil {
			return err
		}
		snapshot = &runtime.RuntimeSnapshot{SHA: sha, Files: files, Complete: true}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return snapshot, nil
}

func (s *session) blob(ctx context.Context, repository string, blobID *string) ([]byte, error) {
	if blobID == nil || *blobID == "" {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	result, _, err := read(ctx, func(ctx context.Context) (*cc.GetBlobOutput, error) {
		return s.codecommit.GetBlob(ctx, &cc.GetBlobInput{RepositoryName: aws.String(repository), BlobId: blobID})
	})
	if err != nil {
		return nil, err
	}
	if result.Content == nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	return result.Content, nil
}

func (s *session) differences(ctx context.Context, repository, before, after string) ([]types.Difference, error) {
	output := []types.Difference{}
	var token *string
	for page := 0; page < maxPages; page++ {
		result, _, err := read(ctx, func(ctx context.Context) (*cc.GetDifferencesOutput, error) {
			return s.codecommit.GetDifferences(ctx, &cc.GetDifferencesInput{
				RepositoryName: aws.String(repository), BeforeCommitSpecifier: aws.String(before),
				AfterCommitSpecifier: aws.String(after), MaxResults: aws.Int32(100), NextToken: token,
			})
		})
		if err != nil {
			return nil, err
		}
		output = append(output, result.Differences...)
		token = result.NextToken
		if token == nil || *token == "" {
			return output, nil
		}
	}
	return nil, domain.NewError(domain.ProviderUnavailable)
}

func regularMode(mode *string) bool {
	return mode == nil || *mode == "100644" || *mode == "100755"
}

// diffFile is a difference's diff file, computed from its blobs, and whether it is complete.
func (s *session) diffFile(ctx context.Context, repository string, difference types.Difference) (cstore.DiffFile, bool, error) {
	before, after := difference.BeforeBlob, difference.AfterBlob
	var pathOf *string
	if after != nil {
		pathOf = after.Path
	} else if before != nil {
		pathOf = before.Path
	}
	path, err := relative(pathOf)
	if err != nil {
		return cstore.DiffFile{}, false, err
	}
	var previousPath *string
	if before != nil && after != nil && aws.ToString(before.Path) != "" && aws.ToString(after.Path) != "" && *before.Path != *after.Path {
		previous, err := relative(before.Path)
		if err != nil {
			return cstore.DiffFile{}, false, err
		}
		previousPath = &previous
	}
	file := cstore.DiffFile{Path: path, PreviousPath: previousPath}
	if previousPath != nil {
		file.Kind = cstore.Renamed
		return file, true, nil
	}
	if (before != nil && !regularMode(before.Mode)) || (after != nil && !regularMode(after.Mode)) {
		file.Kind = cstore.KindUnknown
		return file, true, nil
	}
	old, next := []byte{}, []byte{}
	if before != nil {
		if old, err = s.blob(ctx, repository, before.BlobId); err != nil {
			return cstore.DiffFile{}, false, err
		}
	}
	if after != nil {
		if next, err = s.blob(ctx, repository, after.BlobId); err != nil {
			return cstore.DiffFile{}, false, err
		}
	}
	if len(old) > maxFileBytes || len(next) > maxFileBytes {
		file.Kind = cstore.KindUnknown
		return file, false, nil
	}
	if values.IsBinary(old) || values.IsBinary(next) {
		file.Kind = cstore.Binary
		return file, true, nil
	}
	patch := linediff.UnifiedPatch(string(old), string(next))
	if patch == nil {
		file.Kind = cstore.KindUnknown
		return file, false, nil
	}
	file.Additions, file.Deletions, file.Patch = float64(patch.Additions), float64(patch.Deletions), &patch.Patch
	file.Kind = cstore.PurpleText
	if values.IsGeneratedPath(path) {
		file.Kind = cstore.Generated
	}
	return file, true, nil
}

func (a *Source) url(connection source.Target, id string) (string, error) {
	region, err := a.region(connection.Origin)
	if err != nil {
		return "", err
	}
	return values.ProviderURL("https://" + region + ".console.aws.amazon.com/codesuite/codecommit/repositories/" +
		url.PathEscape(connection.Repository) + "/pull-requests/" + id + "/details?region=" + region)
}

func (s *session) pullRequest(ctx context.Context, id string) (*types.PullRequest, error) {
	result, found, err := read(ctx, func(ctx context.Context) (*cc.GetPullRequestOutput, error) {
		return s.codecommit.GetPullRequest(ctx, &cc.GetPullRequestInput{PullRequestId: aws.String(id)})
	}, "PullRequestDoesNotExistException")
	if err != nil || !found {
		return nil, err
	}
	return result.PullRequest, nil
}

func firstTarget(value *types.PullRequest) *types.PullRequestTarget {
	if value == nil || len(value.PullRequestTargets) == 0 {
		return nil
	}
	return &value.PullRequestTargets[0]
}

func (a *Source) readPull(ctx context.Context, s *session, connection source.Target, id string) (*cstore.RemotePull, error) {
	value, err := s.pullRequest(ctx, id)
	if err != nil {
		return nil, err
	}
	if value == nil || aws.ToString(value.PullRequestId) != id || value.PullRequestId == nil {
		return nil, domain.NewError(domain.NotFound)
	}
	if len(value.PullRequestTargets) != 1 || aws.ToString(value.PullRequestTargets[0].RepositoryName) != connection.Repository || value.PullRequestTargets[0].RepositoryName == nil {
		return nil, domain.NewError(domain.NotFound)
	}
	t := value.PullRequestTargets[0]
	headSHA, err := commit(t.SourceCommit)
	if err != nil {
		return nil, err
	}
	baseBranch, err := reference(t.DestinationReference)
	if err != nil {
		return nil, err
	}
	baseHead, err := s.branchHead(ctx, connection.Repository, baseBranch)
	if err != nil {
		return nil, err
	}
	if baseHead == nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	baseSHA := *baseHead
	mergeBaseRef := t.MergeBase
	if mergeBaseRef == nil {
		mergeBaseRef = t.DestinationCommit
	}
	mergeBase, err := commit(mergeBaseRef)
	if err != nil {
		return nil, err
	}
	differences, err := s.differences(ctx, connection.Repository, mergeBase, headSHA)
	if err != nil {
		return nil, err
	}
	files := []cstore.DiffFile{}
	complete := true
	for _, difference := range differences {
		file, whole, err := s.diffFile(ctx, connection.Repository, difference)
		if err != nil {
			return nil, err
		}
		files = append(files, file)
		complete = complete && whole
	}
	merged := t.MergeMetadata != nil && t.MergeMetadata.IsMerged
	state := cstore.RemotePullState("open")
	switch {
	case merged:
		state = "merged"
	case value.PullRequestStatus == types.PullRequestStatusEnumClosed:
		state = "closed"
	}
	// Approval rules other than Milo's, template-derived ones included, are the repository's own protection; a
	// rule whose approvals cannot be read leaves the protected count unknown.
	required, known := 0.0, true
	for _, rule := range value.ApprovalRules {
		if rule.ApprovalRuleName != nil && *rule.ApprovalRuleName == tierRule {
			continue
		}
		var parsed *ruleStatement
		if aws.ToString(rule.ApprovalRuleContent) != "" {
			parsed = approvalRule(*rule.ApprovalRuleContent)
		}
		if parsed == nil {
			known = false
			continue
		}
		required = max(required, float64(parsed.required))
	}
	pull := &cstore.RemotePull{RemoteID: id, BaseBranch: baseBranch, HeadSHA: headSHA, BaseSHA: baseSHA, State: state, Files: files, Complete: complete, Labels: []string{}, Checks: []cstore.CiCheck{}}
	if known {
		pull.RequiredApprovals = schemaset.Of(required)
	} else {
		pull.RequiredApprovals = schemaset.Null[float64]()
	}
	if merged && t.MergeMetadata.MergeCommitId != nil && commitID.MatchString(*t.MergeMetadata.MergeCommitId) {
		pull.MergeCommitSHA = source.Ptr(*t.MergeMetadata.MergeCommitId)
	}
	var approvalsSatisfied, conflict, upToDate *bool
	if state == "open" {
		evaluation, _, err := read(ctx, func(ctx context.Context) (*cc.EvaluatePullRequestApprovalRulesOutput, error) {
			return s.codecommit.EvaluatePullRequestApprovalRules(ctx, &cc.EvaluatePullRequestApprovalRulesInput{PullRequestId: aws.String(id), RevisionId: value.RevisionId})
		})
		// Unobservable approval state remains unknown and never satisfies merge conditions. An overridden rule
		// set is not an approval: Milo never merges on someone else's override.
		if err == nil && evaluation.Evaluation != nil {
			approvalsSatisfied = source.Ptr(evaluation.Evaluation.Approved && !evaluation.Evaluation.Overridden)
		}
		mergeable := func(option types.MergeOptionTypeEnum) *bool {
			result, _, err := read(ctx, func(ctx context.Context) (*cc.GetMergeConflictsOutput, error) {
				return s.codecommit.GetMergeConflicts(ctx, &cc.GetMergeConflictsInput{
					RepositoryName: aws.String(connection.Repository), DestinationCommitSpecifier: aws.String(baseSHA),
					SourceCommitSpecifier: aws.String(headSHA), MergeOption: option,
				})
			})
			if err != nil {
				return nil
			}
			return source.Ptr(result.Mergeable)
		}
		if integrable := mergeable(types.MergeOptionTypeEnumSquashMerge); integrable != nil {
			conflict = source.Ptr(!*integrable)
		}
		upToDate = mergeable(types.MergeOptionTypeEnumFastForwardMerge)
	}
	var buildClient *codebuild.Client
	if state == "open" && len(connection.RequiredCI) > 0 {
		buildClient = s.codebuild()
	}
	since := committedAt(ctx, s, connection.Repository, headSHA)
	for _, name := range unique(connection.RequiredCI) {
		if buildClient == nil {
			pull.Checks = append(pull.Checks, cstore.CiCheck{Name: name, HeadSHA: headSHA, Status: cstore.CiCheckStatusUnknown})
			continue
		}
		var against *string
		if isTrue(upToDate) {
			against = &baseSHA
		}
		pull.Checks = append(pull.Checks, buildCheck(ctx, buildClient, name, headSHA, against, since))
	}
	pull.URL, err = a.url(connection, id)
	if err != nil {
		return nil, err
	}
	branch, err := reference(t.SourceReference)
	if err != nil {
		return nil, err
	}
	pull.Branch = branch
	pull.Title = aws.ToString(value.Title)
	pull.Draft = strings.HasPrefix(pull.Title, draftPrefix)
	pull.ApprovalsSatisfied = approvalsSatisfied
	// Approval rules, including template-derived ones, are CodeCommit's only merge protection.
	pull.ProtectionSatisfied = approvalsSatisfied
	pull.Conflict = conflict
	if upToDate == nil {
		pull.UpToDate = schemaset.Null[bool]()
	} else {
		pull.UpToDate = schemaset.Of(*upToDate)
	}
	return pull, nil
}

// Pull reads the pull request remoteID, with its locally computed diff and the registered CI of its head.
func (a *Source) Pull(ctx context.Context, connection source.Target, credential source.Credential, remoteID string) (*cstore.RemotePull, error) {
	if !source.Digits.MatchString(remoteID) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	var pull *cstore.RemotePull
	err := a.open(ctx, connection, credential, func(ctx context.Context, s *session) error {
		var err error
		pull, err = a.readPull(ctx, s, connection, remoteID)
		return err
	})
	return pull, err
}

// ContainsCommit reports whether commit is version or in its history: CodeCommit can fast-forward from commit
// to version exactly then. A commit the repository does not know is unknown (nil); a failed request is a
// fixed category.
func (a *Source) ContainsCommit(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, version, commitSHA string) (*bool, error) {
	if !commitID.MatchString(version) || !commitID.MatchString(commitSHA) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	if version == commitSHA {
		return source.Ptr(true), nil
	}
	var answer *bool
	err := a.open(ctx, target(connection), credential, func(ctx context.Context, s *session) error {
		result, found, err := read(ctx, func(ctx context.Context) (*cc.GetMergeConflictsOutput, error) {
			return s.codecommit.GetMergeConflicts(ctx, &cc.GetMergeConflictsInput{
				RepositoryName: aws.String(connection.Repository), DestinationCommitSpecifier: aws.String(commitSHA),
				SourceCommitSpecifier: aws.String(version), MergeOption: types.MergeOptionTypeEnumFastForwardMerge,
			})
		}, "CommitDoesNotExistException")
		if err != nil {
			return err
		}
		if found {
			answer = source.Ptr(result.Mergeable)
		}
		return nil
	})
	return answer, err
}

func (a *Source) locate(ctx context.Context, s *session, connection source.Target, branch string) (*string, error) {
	for _, status := range []types.PullRequestStatusEnum{types.PullRequestStatusEnumOpen, types.PullRequestStatusEnumClosed} {
		found, err := a.onBranch(ctx, s, connection, branch, status, true)
		if err != nil {
			return nil, err
		}
		if len(found) > 0 {
			return &found[0].id, nil
		}
	}
	return nil, nil
}

type branchPull struct {
	id    string
	value *types.PullRequest
}

// onBranch is the pull requests of status whose source is branch in this repository, newest first; with
// first, only the newest one. Every page is listed, so a read that cannot list them all fails.
func (a *Source) onBranch(ctx context.Context, s *session, connection source.Target, branch string, status types.PullRequestStatusEnum, first bool) ([]branchPull, error) {
	var ids []string
	var token *string
	for page := 0; ; page++ {
		if page >= maxPages {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		result, _, err := read(ctx, func(ctx context.Context) (*cc.ListPullRequestsOutput, error) {
			return s.codecommit.ListPullRequests(ctx, &cc.ListPullRequestsInput{
				RepositoryName: aws.String(connection.Repository), PullRequestStatus: status, MaxResults: aws.Int32(100), NextToken: token,
			})
		})
		if err != nil {
			return nil, err
		}
		ids = append(ids, result.PullRequestIds...)
		token = result.NextToken
		if token == nil || *token == "" {
			break
		}
	}
	sort.SliceStable(ids, func(i, j int) bool { return values.JSNumber(ids[j]) < values.JSNumber(ids[i]) })
	found := []branchPull{}
	for _, id := range ids {
		value, err := s.pullRequest(ctx, id)
		if err != nil {
			return nil, err
		}
		t := firstTarget(value)
		if t == nil || t.RepositoryName == nil || *t.RepositoryName != connection.Repository || t.SourceReference == nil {
			continue
		}
		ref, err := reference(t.SourceReference)
		if err != nil {
			return nil, err
		}
		if ref == branch {
			found = append(found, branchPull{id: id, value: value})
			if first {
				break
			}
		}
	}
	return found, nil
}

// BranchPulls is every pull request, open or closed, whose source is branch, with whether its author is the
// role session Milo assumes with this connection's delegation, as Milo's own comments are recognised.
func (a *Source) BranchPulls(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, branch string) ([]source.BranchPull, error) {
	pulls := []source.BranchPull{}
	err := a.open(ctx, target(connection), credential, func(ctx context.Context, s *session) error {
		for _, status := range []types.PullRequestStatusEnum{types.PullRequestStatusEnumOpen, types.PullRequestStatusEnumClosed} {
			found, err := a.onBranch(ctx, s, target(connection), branch, status, false)
			if err != nil {
				return err
			}
			for _, item := range found {
				pulls = append(pulls, source.BranchPull{RemoteID: item.id, Milo: miloAuthor(credential, item.value.AuthorArn)})
			}
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return pulls, nil
}

// FindPull reads the newest open pull request of branch, or else its newest closed one; nil when it has none.
func (a *Source) FindPull(ctx context.Context, connection source.Target, credential source.Credential, branch string) (*cstore.RemotePull, error) {
	var pull *cstore.RemotePull
	err := a.open(ctx, connection, credential, func(ctx context.Context, s *session) error {
		id, err := a.locate(ctx, s, connection, branch)
		if err != nil || id == nil {
			return err
		}
		pull, err = a.readPull(ctx, s, connection, *id)
		return err
	})
	return pull, err
}

// ReadBranch is the commit the branch points to (GetBranch); nil when CodeCommit answers it does not exist.
func (a *Source) ReadBranch(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, branch string) (*string, error) {
	var head *string
	err := a.open(ctx, target(connection), credential, func(ctx context.Context, s *session) error {
		var err error
		head, err = s.branchHead(ctx, connection.Repository, branch)
		return err
	})
	return head, err
}

type version struct {
	content []byte
	mode    types.FileModeTypeEnum
}

func (s *session) version(ctx context.Context, repository, commitSpecifier, filePath string) (*version, error) {
	result, found, err := read(ctx, func(ctx context.Context) (*cc.GetFileOutput, error) {
		return s.codecommit.GetFile(ctx, &cc.GetFileInput{RepositoryName: aws.String(repository), CommitSpecifier: aws.String(commitSpecifier), FilePath: aws.String(filePath)})
	}, "FileDoesNotExistException", "PathDoesNotExistException")
	if err != nil || !found {
		return nil, err
	}
	if result.FileContent == nil || result.FileMode == "" {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	return &version{content: result.FileContent, mode: result.FileMode}, nil
}

// Publish writes the candidate as one conditional commit on the Milo branch and opens or updates its pull
// request. An update goes only to the pull request Milo recorded and only while it is open at the expected
// head; a first pull request goes only onto a branch that shows none. A branch whose history lacks the tested
// base is first merged with it. A commit past CodeCommit's limits is refused before anything is written.
func (a *Source) Publish(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, input source.PublishInput, authorize source.Authorize) (*cstore.RemotePull, error) {
	if !source.MiloBranch.MatchString(input.Branch) || !commitID.MatchString(input.BaseSHA) ||
		(input.ExpectedPull != nil && !source.Digits.MatchString(*input.ExpectedPull)) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	t := target(connection)
	var remote *cstore.RemotePull
	err := a.open(ctx, t, credential, func(ctx context.Context, s *session) error {
		var err error
		remote, err = a.publish(ctx, s, t, input, authorize)
		return err
	})
	return remote, err
}

func (a *Source) publish(ctx context.Context, s *session, connection source.Target, input source.PublishInput, authorize source.Authorize) (*cstore.RemotePull, error) {
	repositoryName := connection.Repository
	c := s.codecommit
	current, err := a.inspect(ctx, s, connection)
	if err != nil {
		return nil, err
	}
	if current.RepositoryID != connection.RepositoryID || isFalse(current.Capabilities.Publish) {
		return nil, domain.NewError(domain.ProviderDenied)
	}
	if current.BranchSHA != input.BaseSHA {
		return nil, domain.NewError(domain.Conflict)
	}
	existingID := input.ExpectedPull
	if existingID == nil {
		if existingID, err = a.locate(ctx, s, connection, input.Branch); err != nil {
			return nil, err
		}
	}
	var existing *cstore.RemotePull
	if existingID != nil {
		if existing, err = a.readPull(ctx, s, connection, *existingID); err != nil {
			return nil, err
		}
	}
	if existing != nil && (existing.State != "open" || existing.Branch != input.Branch) {
		return nil, domain.NewError(domain.Conflict)
	}
	var existingHead *string
	if existing != nil {
		existingHead = &existing.HeadSHA
	}
	if !source.SameHead(existingHead, input.ExpectedHead) {
		return nil, domain.NewError(domain.Conflict)
	}
	branchHead, err := s.branchHead(ctx, repositoryName, input.Branch)
	if err != nil {
		return nil, err
	}
	// A branch left at the base by an interrupted first publication carries no candidate content.
	reusableBase := existing == nil && input.ExpectedHead == nil && branchHead != nil && *branchHead == input.BaseSHA
	if !source.SameHead(branchHead, input.ExpectedHead) && !reusableBase {
		return nil, domain.NewError(domain.Conflict)
	}
	parent := input.BaseSHA
	if branchHead != nil {
		parent = *branchHead
	}
	// A branch whose history lacks the tested base is first merged with it, so the pull request compares
	// against the current base and shows only the candidate changes instead of other merged work.
	behind := false
	if branchHead != nil && *branchHead != input.BaseSHA {
		contained, err := s.contains(ctx, repositoryName, *branchHead, input.BaseSHA)
		if err != nil {
			return nil, err
		}
		behind = !contained
	}
	if behind {
		// A refused merge permission is learned before anything is sent; an unclear answer is left to the write.
		permissions := []*bool{
			authorized(ctx, func(ctx context.Context) (*cc.CreateUnreferencedMergeCommitOutput, error) {
				return c.CreateUnreferencedMergeCommit(ctx, &cc.CreateUnreferencedMergeCommitInput{
					RepositoryName: aws.String(repositoryName), SourceCommitSpecifier: aws.String(zero),
					DestinationCommitSpecifier: aws.String(zero), MergeOption: types.MergeOptionTypeEnumThreeWayMerge,
				})
			}, "CommitDoesNotExistException"),
			authorized(ctx, func(ctx context.Context) (*cc.MergeBranchesByFastForwardOutput, error) {
				// The target branch names the ref the role's permission is judged on, as in the merge below.
				return c.MergeBranchesByFastForward(ctx, &cc.MergeBranchesByFastForwardInput{
					RepositoryName: aws.String(repositoryName), SourceCommitSpecifier: aws.String(zero),
					DestinationCommitSpecifier: aws.String(input.Branch), TargetBranch: aws.String(input.Branch),
				})
			}, "CommitDoesNotExistException"),
		}
		for _, p := range permissions {
			if isFalse(p) {
				return nil, domain.NewError(domain.ProviderDenied)
			}
		}
		// The merge below is written before the commit, so the commit's size is bounded first, by reads alone: it
		// changes at most the candidate's paths and those the branch changed since it forked from the base.
		fork, _, err := read(ctx, func(ctx context.Context) (*cc.GetMergeConflictsOutput, error) {
			return c.GetMergeConflicts(ctx, &cc.GetMergeConflictsInput{
				RepositoryName: aws.String(repositoryName), DestinationCommitSpecifier: branchHead,
				SourceCommitSpecifier: aws.String(input.BaseSHA), MergeOption: types.MergeOptionTypeEnumThreeWayMerge,
			})
		})
		if err != nil {
			return nil, err
		}
		if fork.BaseCommitId == nil || !commitID.MatchString(*fork.BaseCommitId) {
			return nil, domain.NewError(domain.ProviderUnavailable)
		}
		touched := map[string]bool{}
		for _, change := range input.Changes {
			touched[change.Path] = true
		}
		differences, err := s.differences(ctx, repositoryName, *fork.BaseCommitId, *branchHead)
		if err != nil {
			return nil, err
		}
		for _, difference := range differences {
			for _, blob := range []*types.BlobMetadata{difference.BeforeBlob, difference.AfterBlob} {
				if blob != nil && aws.ToString(blob.Path) != "" {
					path, err := relative(blob.Path)
					if err != nil {
						return nil, err
					}
					touched[path] = true
				}
			}
		}
		if len(touched) > sourceproviders.CodeCommitCommitFiles {
			return nil, &source.CommitLimitExceeded{}
		}
	}
	// Candidate changes describe the tested base tree, not an incremental patch over the previous pull request.
	var order []string
	desired := map[string]*version{}
	set := func(path string, v *version) {
		if _, ok := desired[path]; !ok {
			order = append(order, path)
		}
		desired[path] = v
	}
	for _, change := range input.Changes {
		if err := source.CheckPath(change.Path); err != nil {
			return nil, err
		}
		if strings.HasPrefix(change.Path, ".git/") {
			return nil, domain.NewError(domain.InvalidInput)
		}
		if change.Content == nil {
			set(change.Path, nil)
			continue
		}
		prior, err := s.version(ctx, repositoryName, input.BaseSHA, change.Path)
		if err != nil {
			return nil, err
		}
		mode := types.FileModeTypeEnumNormal
		if change.Executable == nil {
			if prior != nil && prior.mode == types.FileModeTypeEnumExecutable {
				mode = types.FileModeTypeEnumExecutable
			}
		} else if *change.Executable {
			mode = types.FileModeTypeEnumExecutable
		}
		set(change.Path, &version{content: values.ContentBytes(*change.Content, change.Encoding == cstore.Base64), mode: mode})
	}
	if behind {
		merged, err := write(ctx, authorize, func(ctx context.Context) (*cc.CreateUnreferencedMergeCommitOutput, error) {
			return c.CreateUnreferencedMergeCommit(ctx, &cc.CreateUnreferencedMergeCommitInput{
				RepositoryName: aws.String(repositoryName), SourceCommitSpecifier: aws.String(input.BaseSHA),
				DestinationCommitSpecifier: aws.String(parent), MergeOption: types.MergeOptionTypeEnumThreeWayMerge,
				// Conflicting paths take the base version; the commit below writes the complete candidate.
				ConflictResolutionStrategy: types.ConflictResolutionStrategyTypeEnumAcceptSource,
				AuthorName:                 aws.String("Milo"), Email: aws.String("milo@localhost"),
				CommitMessage: aws.String("Milo task " + input.TaskID + ": include the tested base"),
			})
		})
		if err != nil {
			return nil, err
		}
		if merged.CommitId == nil || !commitID.MatchString(*merged.CommitId) {
			return nil, domain.NewError(domain.OutcomeUnknown)
		}
		// A fast-forward moves the branch only while its tip is in the merge commit's history, so a concurrent
		// human commit refuses it instead of being overwritten.
		if _, err := write(ctx, authorize, func(ctx context.Context) (*cc.MergeBranchesByFastForwardOutput, error) {
			return c.MergeBranchesByFastForward(ctx, &cc.MergeBranchesByFastForwardInput{
				RepositoryName: aws.String(repositoryName), SourceCommitSpecifier: merged.CommitId,
				DestinationCommitSpecifier: aws.String(input.Branch), TargetBranch: aws.String(input.Branch),
			})
		}); err != nil {
			return nil, err
		}
		parent = *merged.CommitId
	}
	if parent != input.BaseSHA {
		differences, err := s.differences(ctx, repositoryName, input.BaseSHA, parent)
		if err != nil {
			return nil, err
		}
		for _, difference := range differences {
			for _, blob := range []*types.BlobMetadata{difference.BeforeBlob, difference.AfterBlob} {
				if blob == nil || aws.ToString(blob.Path) == "" {
					continue
				}
				path, err := relative(blob.Path)
				if err != nil {
					return nil, err
				}
				if _, ok := desired[path]; ok {
					continue
				}
				v, err := s.version(ctx, repositoryName, input.BaseSHA, path)
				if err != nil {
					return nil, err
				}
				set(path, v)
			}
		}
	}
	var putFiles []types.PutFileEntry
	var deleteFiles []types.DeleteFileEntry
	var setFileModes []types.SetFileModeEntry
	for _, filePath := range order {
		want := desired[filePath]
		present, err := s.version(ctx, repositoryName, parent, filePath)
		if err != nil {
			return nil, err
		}
		switch {
		case want == nil:
			if present != nil {
				deleteFiles = append(deleteFiles, types.DeleteFileEntry{FilePath: aws.String(filePath)})
			}
		case present == nil || string(present.content) != string(want.content):
			putFiles = append(putFiles, types.PutFileEntry{FilePath: aws.String(filePath), FileContent: want.content, FileMode: want.mode})
		case present.mode != want.mode:
			setFileModes = append(setFileModes, types.SetFileModeEntry{FilePath: aws.String(filePath), FileMode: want.mode})
		}
	}
	// CodeCommit takes at most 100 files and 6 MB per file in one commit. A commit past that is refused before
	// the branch or the commit is written, so the refusal is certain and holds no later write back.
	tooLarge := false
	for _, entry := range putFiles {
		if len(entry.FileContent) > sourceproviders.CodeCommitCommitFileBytes {
			tooLarge = true
		}
	}
	if len(putFiles)+len(deleteFiles)+len(setFileModes) > sourceproviders.CodeCommitCommitFiles || tooLarge {
		return nil, &source.CommitLimitExceeded{}
	}
	var head string
	if len(putFiles) == 0 && len(deleteFiles) == 0 && len(setFileModes) == 0 {
		if parent == input.BaseSHA {
			return nil, domain.NewError(domain.NotReady)
		}
		head = parent
	} else {
		if branchHead == nil {
			if _, err := write(ctx, authorize, func(ctx context.Context) (*cc.CreateBranchOutput, error) {
				return c.CreateBranch(ctx, &cc.CreateBranchInput{RepositoryName: aws.String(repositoryName), BranchName: aws.String(input.Branch), CommitId: aws.String(input.BaseSHA)})
			}); err != nil {
				return nil, err
			}
		}
		created, err := write(ctx, authorize, func(ctx context.Context) (*cc.CreateCommitOutput, error) {
			return c.CreateCommit(ctx, &cc.CreateCommitInput{
				RepositoryName: aws.String(repositoryName), BranchName: aws.String(input.Branch), ParentCommitId: aws.String(parent),
				AuthorName: aws.String("Milo"), Email: aws.String("milo@localhost"), CommitMessage: aws.String("Milo task " + input.TaskID),
				PutFiles: putFiles, DeleteFiles: deleteFiles, SetFileModes: setFileModes,
			})
		})
		if err != nil {
			return nil, err
		}
		if created.CommitId == nil || !commitID.MatchString(*created.CommitId) {
			return nil, domain.NewError(domain.OutcomeUnknown)
		}
		head = *created.CommitId
	}
	prefix := ""
	if input.Draft {
		prefix = draftPrefix
	}
	title := js.SliceUTF16(prefix+input.Title, 0, maxTitle)
	description := js.SliceUTF16(input.Body, 0, maxDescription)
	var id string
	if existing != nil {
		id = existing.RemoteID
		value, err := s.pullRequest(ctx, existing.RemoteID)
		if err != nil {
			return nil, err
		}
		if value == nil {
			return nil, domain.NewError(domain.Conflict)
		}
		if value.Title == nil || *value.Title != title {
			if _, err := write(ctx, authorize, func(ctx context.Context) (*cc.UpdatePullRequestTitleOutput, error) {
				return c.UpdatePullRequestTitle(ctx, &cc.UpdatePullRequestTitleInput{PullRequestId: aws.String(existing.RemoteID), Title: aws.String(title)})
			}); err != nil {
				return nil, err
			}
		}
		if aws.ToString(value.Description) != description {
			if _, err := write(ctx, authorize, func(ctx context.Context) (*cc.UpdatePullRequestDescriptionOutput, error) {
				return c.UpdatePullRequestDescription(ctx, &cc.UpdatePullRequestDescriptionInput{PullRequestId: aws.String(existing.RemoteID), Description: aws.String(description)})
			}); err != nil {
				return nil, err
			}
		}
	} else {
		// The provider deduplicates a repeated creation of the same task head.
		token := sha256.Sum256([]byte(input.TaskID + ":" + input.Branch + ":" + head))
		created, err := write(ctx, authorize, func(ctx context.Context) (*cc.CreatePullRequestOutput, error) {
			return c.CreatePullRequest(ctx, &cc.CreatePullRequestInput{
				Title: aws.String(title), Description: aws.String(description),
				Targets:            []types.Target{{RepositoryName: aws.String(repositoryName), SourceReference: aws.String(input.Branch), DestinationReference: aws.String(connection.Branch)}},
				ClientRequestToken: aws.String(hex.EncodeToString(token[:])),
			})
		})
		if err != nil {
			return nil, err
		}
		if created.PullRequest == nil || !source.Digits.MatchString(aws.ToString(created.PullRequest.PullRequestId)) {
			return nil, domain.NewError(domain.OutcomeUnknown)
		}
		id = *created.PullRequest.PullRequestId
	}
	remote, err := a.readPull(ctx, s, connection, id)
	if err != nil {
		return nil, err
	}
	if remote.HeadSHA != head || remote.Draft != input.Draft {
		return nil, domain.NewError(domain.OutcomeUnknown)
	}
	return remote, nil
}

// SetTierLabel refuses with not_ready: CodeCommit pull requests have no labels, so tiers are shown in the Milo
// comment only and nothing is sent.
func (a *Source) SetTierLabel(context.Context, cstore.SourceConnection, source.Credential, *cstore.RemotePull, *reviewtier.Tier, source.Authorize) error {
	return domain.NewError(domain.NotReady)
}

// UpsertTierComment posts the Milo tier comment on the pull request's current revision, or updates the one
// Milo posted in place. The head must still be the one the tier was judged for.
func (a *Source) UpsertTierComment(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, commentID *string, body string, authorize source.Authorize) (string, error) {
	if !strings.Contains(body, reviewtier.TierCommentMarker) {
		return "", domain.NewError(domain.InvalidInput)
	}
	var id string
	err := a.open(ctx, target(connection), credential, func(ctx context.Context, s *session) error {
		if commentID != nil && *commentID != "" {
			result, err := write(ctx, authorize, func(ctx context.Context) (*cc.UpdateCommentOutput, error) {
				return s.codecommit.UpdateComment(ctx, &cc.UpdateCommentInput{CommentId: commentID, Content: aws.String(body)})
			})
			if err != nil {
				return err
			}
			if result.Comment == nil || aws.ToString(result.Comment.CommentId) != *commentID {
				return domain.NewError(domain.OutcomeUnknown)
			}
			id = *commentID
			return nil
		}
		value, err := s.pullRequest(ctx, pull.RemoteID)
		if err != nil {
			return err
		}
		t := firstTarget(value)
		if t == nil || aws.ToString(t.RepositoryName) != connection.Repository || t.SourceCommit == nil || *t.SourceCommit != pull.HeadSHA {
			return domain.NewError(domain.Conflict)
		}
		before, err := commit(t.DestinationCommit)
		if err != nil {
			return err
		}
		after, err := commit(t.SourceCommit)
		if err != nil {
			return err
		}
		result, err := write(ctx, authorize, func(ctx context.Context) (*cc.PostCommentForPullRequestOutput, error) {
			return s.codecommit.PostCommentForPullRequest(ctx, &cc.PostCommentForPullRequestInput{
				PullRequestId: aws.String(pull.RemoteID), RepositoryName: aws.String(connection.Repository),
				BeforeCommitId: aws.String(before), AfterCommitId: aws.String(after), Content: aws.String(body),
			})
		})
		if err != nil {
			return err
		}
		if result.Comment == nil || result.Comment.CommentId == nil {
			return domain.NewError(domain.OutcomeUnknown)
		}
		id = *result.Comment.CommentId
		return nil
	})
	return id, err
}

// ReviewState is the approval states of the pull request's current revision, the commits reachable from the
// head along every parent until a head Milo published or the merge base, and Milo's approval rule with its
// override state. A person's merge commit brings the commits behind its other parents into the list.
// CodeCommit names commit authors by email only, so commits never carry a provider identity. A walk beyond
// the bound is incomplete.
func (a *Source) ReviewState(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, miloHeads []string) (*source.PullReviewState, error) {
	var state *source.PullReviewState
	err := a.open(ctx, target(connection), credential, func(ctx context.Context, s *session) error {
		value, err := s.pullRequest(ctx, pull.RemoteID)
		if err != nil {
			return err
		}
		t := firstTarget(value)
		if value == nil || aws.ToString(value.RevisionId) == "" || t == nil || aws.ToString(t.RepositoryName) != connection.Repository {
			return domain.NewError(domain.NotFound)
		}
		headSHA, err := commit(t.SourceCommit)
		if err != nil {
			return err
		}
		states, _, err := read(ctx, func(ctx context.Context) (*cc.GetPullRequestApprovalStatesOutput, error) {
			return s.codecommit.GetPullRequestApprovalStates(ctx, &cc.GetPullRequestApprovalStatesInput{PullRequestId: aws.String(pull.RemoteID), RevisionId: value.RevisionId})
		})
		if err != nil {
			return err
		}
		reviews := []source.PullReview{}
		for _, item := range states.Approvals {
			if item.UserArn == nil {
				continue
			}
			review := source.PullReview{Identity: *item.UserArn, State: source.Dismissed, SHA: source.Ptr(headSHA)}
			if item.ApprovalState == types.ApprovalStateApprove {
				review.State = source.Approved
			}
			reviews = append(reviews, review)
		}
		mergeBaseRef := t.MergeBase
		if mergeBaseRef == nil {
			mergeBaseRef = t.DestinationCommit
		}
		mergeBase, err := commit(mergeBaseRef)
		if err != nil {
			return err
		}
		stop := map[string]bool{mergeBase: true}
		for _, head := range miloHeads {
			stop[head] = true
		}
		commits := []source.PullCommit{}
		pending := []string{headSHA}
		seen := map[string]bool{}
		complete := true
		for len(pending) > 0 {
			current := pending[0]
			pending = pending[1:]
			if current == "" {
				break
			}
			if stop[current] || seen[current] {
				continue
			}
			seen[current] = true
			if len(commits) >= maxReviewCommits {
				complete = false
				break
			}
			result, _, err := read(ctx, func(ctx context.Context) (*cc.GetCommitOutput, error) {
				return s.codecommit.GetCommit(ctx, &cc.GetCommitInput{RepositoryName: aws.String(connection.Repository), CommitId: aws.String(current)})
			})
			if err != nil {
				return err
			}
			if result.Commit == nil {
				complete = false
				break
			}
			entry := source.PullCommit{SHA: current}
			if result.Commit.Author != nil && aws.ToString(result.Commit.Author.Email) != "" {
				entry.AuthorEmail = source.Ptr(js.ToLowerCase(*result.Commit.Author.Email))
			}
			if result.Commit.Parents != nil {
				entry.Parents = slices.Clone(result.Commit.Parents)
			}
			commits = append(commits, entry)
			pending = append(pending, result.Commit.Parents...)
		}
		var rule *source.ApprovalRule
		for _, owned := range value.ApprovalRules {
			if aws.ToString(owned.ApprovalRuleName) != tierRule || owned.ApprovalRuleName == nil {
				continue
			}
			if aws.ToString(owned.ApprovalRuleContent) != "" {
				parsed := approvalRule(*owned.ApprovalRuleContent)
				evaluation, _, err := read(ctx, func(ctx context.Context) (*cc.EvaluatePullRequestApprovalRulesOutput, error) {
					return s.codecommit.EvaluatePullRequestApprovalRules(ctx, &cc.EvaluatePullRequestApprovalRulesInput{PullRequestId: aws.String(pull.RemoteID), RevisionId: value.RevisionId})
				})
				if err != nil {
					return err
				}
				if parsed != nil {
					rule = &source.ApprovalRule{Required: parsed.required, Members: parsed.members,
						Overridden: evaluation.Evaluation == nil || evaluation.Evaluation.Overridden}
				} else {
					complete = false
				}
			}
			break
		}
		requested := []string{}
		if rule != nil {
			requested = rule.Members
		}
		state = &source.PullReviewState{HeadSHA: headSHA, Reviews: reviews, Commits: commits, Requested: requested, Rule: rule, Complete: complete}
		return nil
	})
	return state, err
}

var mentionChars = regexp.MustCompile("[@<>`\n\r]")

// RequestReview makes Milo's approval rule require Required approvals from exactly the requested reviewers,
// then names them in a pull request comment unless Announce is false. A rule already requiring exactly that is
// not written again; other approval rules are never changed. No approval needed removes only Milo's rule.
func (a *Source) RequestReview(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, request source.ReviewRequest, authorize source.Authorize) error {
	// A rule with fewer reviewers than its count cannot be met, which keeps a raised count in force while too
	// few reviewers qualify; a rule without reviewers would accept anyone's approval, so it is refused.
	if request.Required < 0 || (request.Required != 0 && len(request.Reviewers) == 0) {
		return domain.NewError(domain.InvalidInput)
	}
	return a.open(ctx, target(connection), credential, func(ctx context.Context, s *session) error {
		c := s.codecommit
		value, err := s.pullRequest(ctx, pull.RemoteID)
		if err != nil {
			return err
		}
		t := firstTarget(value)
		if t == nil || aws.ToString(t.RepositoryName) != connection.Repository || t.SourceCommit == nil || *t.SourceCommit != pull.HeadSHA {
			return domain.NewError(domain.Conflict)
		}
		var owned *types.ApprovalRule
		for i := range value.ApprovalRules {
			if aws.ToString(value.ApprovalRules[i].ApprovalRuleName) == tierRule && value.ApprovalRules[i].ApprovalRuleName != nil {
				owned = &value.ApprovalRules[i]
				break
			}
		}
		if request.Required == 0 {
			// No approval is needed any more: Milo removes only its own rule and leaves every other rule.
			if owned != nil {
				_, err := write(ctx, authorize, func(ctx context.Context) (*cc.DeletePullRequestApprovalRuleOutput, error) {
					return c.DeletePullRequestApprovalRule(ctx, &cc.DeletePullRequestApprovalRuleInput{PullRequestId: aws.String(pull.RemoteID), ApprovalRuleName: aws.String(tierRule)})
				})
				return err
			}
			return nil
		}
		pool := make([]string, len(request.Reviewers))
		poolValues := make([]any, len(request.Reviewers))
		for i, reviewer := range request.Reviewers {
			pool[i], poolValues[i] = reviewer.Identity, reviewer.Identity
		}
		content := string(jsjson.MustStringify(jsjson.Obj(
			"Version", "2018-11-08",
			"Statements", []any{jsjson.Obj("Type", "Approvers", "NumberOfApprovalsNeeded", request.Required, "ApprovalPoolMembers", poolValues)},
		)))
		var kept *ruleStatement
		if owned != nil && aws.ToString(owned.ApprovalRuleContent) != "" {
			kept = approvalRule(*owned.ApprovalRuleContent)
		}
		unchanged := kept != nil && kept.required == request.Required && len(kept.members) == len(pool)
		if unchanged {
			for _, identity := range pool {
				if !slices.Contains(kept.members, identity) {
					unchanged = false
				}
			}
		}
		if !unchanged {
			if owned != nil {
				_, err = write(ctx, authorize, func(ctx context.Context) (*cc.UpdatePullRequestApprovalRuleContentOutput, error) {
					return c.UpdatePullRequestApprovalRuleContent(ctx, &cc.UpdatePullRequestApprovalRuleContentInput{PullRequestId: aws.String(pull.RemoteID), ApprovalRuleName: aws.String(tierRule), NewRuleContent: aws.String(content)})
				})
			} else {
				_, err = write(ctx, authorize, func(ctx context.Context) (*cc.CreatePullRequestApprovalRuleOutput, error) {
					return c.CreatePullRequestApprovalRule(ctx, &cc.CreatePullRequestApprovalRuleInput{PullRequestId: aws.String(pull.RemoteID), ApprovalRuleName: aws.String(tierRule), ApprovalRuleContent: aws.String(content)})
				})
			}
			if err != nil {
				return err
			}
		}
		if request.Announce != nil && !*request.Announce {
			return nil
		}
		before, err := commit(t.DestinationCommit)
		if err != nil {
			return err
		}
		after, err := commit(t.SourceCommit)
		if err != nil {
			return err
		}
		names := make([]string, len(request.Reviewers))
		for i, reviewer := range request.Reviewers {
			names[i] = mentionChars.ReplaceAllString(reviewer.DisplayName, " ")
		}
		text := fmt.Sprintf("Milo 리뷰 요청: 필요 승인 %d건 · 요청 대상 ", request.Required) + strings.Join(names, ", ")
		_, err = write(ctx, authorize, func(ctx context.Context) (*cc.PostCommentForPullRequestOutput, error) {
			return c.PostCommentForPullRequest(ctx, &cc.PostCommentForPullRequestInput{
				PullRequestId: aws.String(pull.RemoteID), RepositoryName: aws.String(connection.Repository),
				BeforeCommitId: aws.String(before), AfterCommitId: aws.String(after), Content: aws.String(text),
			})
		})
		return err
	})
}

// WithdrawReview removes Milo's approval rule, which is CodeCommit's review request, and only that rule.
func (a *Source) WithdrawReview(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, _ []string, authorize source.Authorize) error {
	return a.RequestReview(ctx, connection, credential, pull, source.ReviewRequest{Required: 0, Reviewers: []source.Reviewer{}}, authorize)
}

// TierComment is the Milo tier comment: only a comment Milo's own role session wrote, never a copied marker.
// A longer comment list than Milo reads cannot prove the comment is absent (provider_unavailable).
func (a *Source) TierComment(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull) (*source.TierComment, error) {
	var found *source.TierComment
	err := a.open(ctx, target(connection), credential, func(ctx context.Context, s *session) error {
		var token *string
		for page := 0; page < maxPages; page++ {
			result, _, err := read(ctx, func(ctx context.Context) (*cc.GetCommentsForPullRequestOutput, error) {
				return s.codecommit.GetCommentsForPullRequest(ctx, &cc.GetCommentsForPullRequestInput{
					PullRequestId: aws.String(pull.RemoteID), RepositoryName: aws.String(connection.Repository), NextToken: token,
				})
			})
			if err != nil {
				return err
			}
			for _, thread := range result.CommentsForPullRequestData {
				for _, comment := range thread.Comments {
					if !comment.Deleted && aws.ToString(comment.CommentId) != "" && comment.Content != nil &&
						strings.Contains(*comment.Content, reviewtier.TierCommentMarker) && miloAuthor(credential, comment.AuthorArn) {
						found = &source.TierComment{ID: *comment.CommentId, Body: *comment.Content}
						return nil
					}
				}
			}
			token = result.NextToken
			if token == nil || *token == "" {
				return nil
			}
		}
		return domain.NewError(domain.ProviderUnavailable)
	})
	if err != nil {
		return nil, err
	}
	return found, nil
}

// Merge fast-forwards the target to exactly the checked head once every observed condition holds; the
// provider rejects it if either branch moved.
func (a *Source) Merge(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, requiredCI []string, authorize source.Authorize) error {
	if pull.BaseBranch != connection.Branch {
		return domain.NewError(domain.Conflict)
	}
	t := source.Target{SourceConnection: connection, RequiredCI: requiredCI}
	return a.open(ctx, t, credential, func(ctx context.Context, s *session) error {
		probe, err := a.inspect(ctx, s, t)
		if err != nil {
			return err
		}
		if probe.RepositoryID != connection.RepositoryID {
			return domain.NewError(domain.Conflict)
		}
		current, err := a.readPull(ctx, s, t, pull.RemoteID)
		if err != nil {
			return err
		}
		upToDate, _ := current.UpToDate.Get()
		if probe.BranchSHA != pull.BaseSHA || current.HeadSHA != pull.HeadSHA || current.BaseSHA != pull.BaseSHA ||
			current.BaseBranch != pull.BaseBranch || current.State != "open" || !isFalse(current.Conflict) || !upToDate || current.Draft {
			return domain.NewError(domain.Conflict)
		}
		if !isTrue(probe.Capabilities.Merge) || !isTrue(current.ProtectionSatisfied) || !isTrue(current.ApprovalsSatisfied) ||
			!domain.ExternalChecksPassed(requiredCI, current) {
			return domain.NewError(domain.NotReady)
		}
		_, err = write(ctx, authorize, func(ctx context.Context) (*cc.MergePullRequestByFastForwardOutput, error) {
			return s.codecommit.MergePullRequestByFastForward(ctx, &cc.MergePullRequestByFastForwardInput{
				PullRequestId: aws.String(pull.RemoteID), RepositoryName: aws.String(connection.Repository), SourceCommitId: aws.String(pull.HeadSHA),
			})
		})
		return err
	})
}

var _ source.Closer = (*Source)(nil)

// ClosePull closes the open pull request without merging it (UpdatePullRequestStatus) and then deletes its source
// branch (DeleteBranch) while the branch still points at the pull request's head. A closed pull request stays
// as it is, since CodeCommit never reopens one, and a merged one is refused with conflict before anything is
// sent. It answers whether the branch is gone.
func (a *Source) ClosePull(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, authorize source.Authorize) (bool, error) {
	gone := false
	err := a.open(ctx, target(connection), credential, func(ctx context.Context, s *session) error {
		value, err := s.pullRequest(ctx, pull.RemoteID)
		if err != nil {
			return err
		}
		t := firstTarget(value)
		if value == nil || t == nil || aws.ToString(t.RepositoryName) != connection.Repository {
			return domain.NewError(domain.NotFound)
		}
		if t.MergeMetadata != nil && t.MergeMetadata.IsMerged {
			return domain.NewError(domain.Conflict)
		}
		if value.PullRequestStatus == types.PullRequestStatusEnumOpen {
			if _, err := write(ctx, authorize, func(ctx context.Context) (*cc.UpdatePullRequestStatusOutput, error) {
				return s.codecommit.UpdatePullRequestStatus(ctx, &cc.UpdatePullRequestStatusInput{
					PullRequestId: aws.String(pull.RemoteID), PullRequestStatus: types.PullRequestStatusEnumClosed,
				})
			}); err != nil {
				return err
			}
		}
		branch, err := reference(t.SourceReference)
		if err != nil {
			return err
		}
		head, err := s.branchHead(ctx, connection.Repository, branch)
		if err != nil {
			return err
		}
		if head == nil {
			gone = true
			return nil
		}
		if *head != pull.HeadSHA {
			return nil
		}
		if _, err := write(ctx, authorize, func(ctx context.Context) (*cc.DeleteBranchOutput, error) {
			return s.codecommit.DeleteBranch(ctx, &cc.DeleteBranchInput{RepositoryName: aws.String(connection.Repository), BranchName: aws.String(branch)})
		}); err != nil {
			return err
		}
		gone = true
		return nil
	})
	if err != nil {
		return false, err
	}
	return gone, nil
}

// CIFailures is the failure text CodeBuild keeps for the named failing required projects of the head.
func (a *Source) CIFailures(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, names []string) ([]source.CIFailure, error) {
	return ciFailures(ctx, a.bound(target(connection), credential), connection.Repository, pull, names)
}

// RerunChecks starts the named required CodeBuild projects again for exactly the head.
func (a *Source) RerunChecks(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, pull *cstore.RemotePull, names []string, authorize source.Authorize) ([]string, error) {
	return rerunChecks(ctx, a.bound(target(connection), credential), pull, names, authorize)
}

// CancelMerge does nothing: CodeCommit has no merge queue to cancel.
func (a *Source) CancelMerge(context.Context, cstore.SourceConnection, source.Credential, *cstore.RemotePull, source.Authorize) error {
	return nil
}

// VerifyReviewer asks IAM whether an identity is one person in the repository's account who may read and
// approve its pull requests.
func (a *Source) VerifyReviewer(ctx context.Context, connection cstore.SourceConnection, credential source.Credential, identity string) (*source.ReviewerCheck, error) {
	return verifyReviewer(ctx, target(connection), identity, a.bound(target(connection), credential))
}
