package codecommit

import (
	"context"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/codebuild"
	buildtypes "github.com/aws/aws-sdk-go-v2/service/codebuild/types"
	cc "github.com/aws/aws-sdk-go-v2/service/codecommit"

	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/contract/schemaset"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

const (
	// buildPages is how many pages of a project's builds are listed whatever the head's commit time.
	buildPages = 3
	// maxBuildPages is how many pages are listed at most while the builds listed may still include one of the
	// head (see newestBuild).
	maxBuildPages = 20
	// buildSkew is how much earlier than the head's committer date a build of it may still have started: the
	// date comes from the committer's clock.
	buildSkew = time.Hour
)

// failedBuild are the CodeBuild statuses of a build that ended without success.
var failedBuild = []buildtypes.StatusType{"FAILED", "FAULT", "TIMED_OUT", "STOPPED"}

// ciAccess confirms CI only for the administrator-registered CodeBuild projects: each must be listable and
// its builds readable through the delegated role; none registered leaves CI unverified. It adds the reasons
// people read to reasons.
func ciAccess(ctx context.Context, s *session, projects []string, reasons *[]string) *bool {
	names := unique(projects)
	if len(names) == 0 {
		*reasons = append(*reasons, "필수 CodeBuild 프로젝트가 등록되지 않아 CI 조회를 확인할 수 없습니다.")
		return nil
	}
	client := s.codebuild()
	if client == nil {
		*reasons = append(*reasons, "CodeBuild 엔드포인트가 허용되지 않아 CI 조회를 확인할 수 없습니다.")
		return nil
	}
	result := source.Ptr(true)
	for _, projectName := range names {
		var listed *bool
		_, err := timed(ctx, func(ctx context.Context) (*codebuild.ListBuildsForProjectOutput, error) {
			return client.ListBuildsForProject(ctx, &codebuild.ListBuildsForProjectInput{ProjectName: aws.String(projectName)})
		})
		if err == nil {
			listed = source.Ptr(true)
		} else {
			name := errorName(err)
			if slices.Contains(denied, name) || name == "ResourceNotFoundException" {
				listed = source.Ptr(false)
			}
			if name == "ResourceNotFoundException" {
				*reasons = append(*reasons, "등록한 CodeBuild 프로젝트 "+projectName+"을(를) 찾을 수 없습니다.")
			}
		}
		// Reading a build id that cannot exist shows whether the role may read build results at all: an
		// accepted request confirms it, a denial refutes it, and any other answer leaves it unknown.
		readable := listed
		if listed != nil && *listed {
			_, err := timed(ctx, func(ctx context.Context) (*codebuild.BatchGetBuildsOutput, error) {
				return client.BatchGetBuilds(ctx, &codebuild.BatchGetBuildsInput{Ids: []string{projectName + ":00000000-0000-0000-0000-000000000000"}})
			})
			switch {
			case err == nil:
				readable = source.Ptr(true)
			case slices.Contains(denied, errorName(err)):
				readable = source.Ptr(false)
			default:
				readable = nil
			}
		}
		if readable != nil && !*readable {
			result = source.Ptr(false)
			*reasons = append(*reasons, "위임된 역할로 CodeBuild 프로젝트 "+projectName+"의 빌드를 조회할 수 없습니다.")
		} else if readable == nil && result != nil && *result {
			result = nil
		}
	}
	if result == nil {
		*reasons = append(*reasons, "필수 CodeBuild 빌드 조회 권한을 확인하지 못했습니다.")
	}
	return result
}

// newestOutcome says what newestBuild established.
type newestOutcome int

const (
	buildFound newestOutcome = iota
	// buildNone: the project has no build of the head.
	buildNone
	// buildUnknown: whether it has one is not established.
	buildUnknown
)

func startMillis(t *time.Time) int64 {
	if t == nil {
		return 0
	}
	return t.Round(time.Millisecond).UnixMilli()
}

// committed answers when a commit was made, in milliseconds, and whether that is known; it reads the commit
// only when first asked.
type committed func() (int64, bool)

// committedAt is when the commit sha of the repository was committed, as CodeCommit reads its committer date
// ("<seconds> <offset>"): read once with ctx, on the first ask; a failed read or an unreadable date is not
// known.
func committedAt(ctx context.Context, s *session, repository, sha string) committed {
	return sync.OnceValues(func() (int64, bool) {
		result, _, err := read(ctx, func(ctx context.Context) (*cc.GetCommitOutput, error) {
			return s.codecommit.GetCommit(ctx, &cc.GetCommitInput{RepositoryName: aws.String(repository), CommitId: aws.String(sha)})
		})
		if err == nil && result.Commit != nil && result.Commit.Committer != nil {
			if fields := strings.Fields(aws.ToString(result.Commit.Committer.Date)); len(fields) > 0 {
				if seconds, err := strconv.ParseInt(fields[0], 10, 64); err == nil && seconds > 0 {
					return seconds * 1000, true
				}
			}
		}
		return 0, false
	})
}

// newestBuild is the newest build of a registered project whose resolved source version is exactly the head.
// Builds are listed in the service's default newest-first order; an explicit sort order is never sent because
// the service rejects it for projects with more than 100 builds. A listed build the service cannot return
// leaves the answer unknown whenever it may be the newest build of the head: it is listed before the newest
// readable build of the head, or no readable build of the head exists. Past the first buildPages pages, the
// list is followed only while it may still reach a build of the head: no build of a commit starts before the
// commit was made, so a page listing a build that started more than buildSkew before the head's committer date
// ends the list, and the head has no build. A list followed past maxBuildPages, or past buildPages while the
// commit time is not known, is unknown. Read errors are returned.
func newestBuild(ctx context.Context, client *codebuild.Client, projectName, headSHA string, since committed) (*buildtypes.Build, newestOutcome, error) {
	var token *string
	// A listed build that could not be read may be a newer build of the head than any readable one.
	unread := false
	for page := 0; ; page++ {
		// The earliest start of a readable build on the page; builds on later pages started no later.
		var oldest *time.Time
		listed, _, err := read(ctx, func(ctx context.Context) (*codebuild.ListBuildsForProjectOutput, error) {
			return client.ListBuildsForProject(ctx, &codebuild.ListBuildsForProjectInput{ProjectName: aws.String(projectName), NextToken: token})
		})
		if err != nil {
			return nil, 0, err
		}
		ids := listed.Ids
		if len(ids) > 0 {
			found, _, err := read(ctx, func(ctx context.Context) (*codebuild.BatchGetBuildsOutput, error) {
				return client.BatchGetBuilds(ctx, &codebuild.BatchGetBuildsInput{Ids: ids})
			})
			if err != nil {
				return nil, 0, err
			}
			var matches []buildtypes.Build
			for _, build := range found.Builds {
				if build.StartTime != nil && (oldest == nil || build.StartTime.Before(*oldest)) {
					oldest = build.StartTime
				}
				if aws.ToString(build.ProjectName) == projectName && build.ProjectName != nil &&
					build.ResolvedSourceVersion != nil && *build.ResolvedSourceVersion == headSHA {
					matches = append(matches, build)
				}
			}
			sort.SliceStable(matches, func(i, j int) bool {
				return startMillis(matches[i].StartTime) > startMillis(matches[j].StartTime)
			})
			var match *buildtypes.Build
			if len(matches) > 0 {
				match = &matches[0]
			}
			position := len(ids)
			if match != nil && match.Id != nil {
				position = slices.Index(ids, *match.Id)
			}
			for index, id := range ids {
				if slices.Contains(found.BuildsNotFound, id) && (position < 0 || index < position) {
					unread = true
				}
			}
			if match != nil {
				if unread {
					return nil, buildUnknown, nil
				}
				return match, buildFound, nil
			}
		}
		token = listed.NextToken
		ended := token == nil || *token == ""
		if !ended && page+1 >= buildPages {
			// Past the first pages, absence of this head is established only by its commit time.
			at, known := since()
			if !known || page+1 >= maxBuildPages {
				return nil, buildUnknown, nil
			}
			ended = oldest != nil && startMillis(oldest) < at-buildSkew.Milliseconds()
		}
		if ended {
			if unread {
				return nil, buildUnknown, nil
			}
			return nil, buildNone, nil
		}
	}
}

// buildCheck is the CI result of a registered project for exactly the head, from its newest build. A build
// counts against the current target (baseSHA) only when the head already contains the target tip; the
// fast-forward merge then lands that exact commit. Unreadable or missing builds never pass, and a head
// without a build yet is pending.
func buildCheck(ctx context.Context, client *codebuild.Client, projectName, headSHA string, baseSHA *string, since committed) cstore.CiCheck {
	check := func(status cstore.CiCheckStatus, trusted bool, execution string) cstore.CiCheck {
		c := cstore.CiCheck{Name: projectName, HeadSHA: headSHA, BaseSHA: baseSHA, Status: status, Trusted: trusted, Enforced: trusted}
		if execution != "" {
			c.Execution = schemaset.Of(execution)
		}
		return c
	}
	match, outcome, err := newestBuild(ctx, client, projectName, headSHA, since)
	if err != nil {
		return check(cstore.CiCheckStatusUnknown, false, "")
	}
	switch outcome {
	case buildNone:
		return check(cstore.CiCheckStatusPending, true, "")
	case buildUnknown:
		return check(cstore.CiCheckStatusUnknown, true, "")
	}
	// A re-run is a new build with its own id.
	execution := aws.ToString(match.Id)
	switch {
	case match.BuildStatus == "SUCCEEDED":
		if match.BuildComplete {
			return check(cstore.CiCheckStatusPassed, true, execution)
		}
		return check(cstore.CiCheckStatusUnknown, true, execution)
	case slices.Contains(failedBuild, match.BuildStatus):
		return check(cstore.CiCheckStatusFailed, true, execution)
	case match.BuildStatus == "IN_PROGRESS":
		return check(cstore.CiCheckStatusPending, true, execution)
	}
	return check(cstore.CiCheckStatusUnknown, true, execution)
}

// ciFailures is the failure text CodeBuild keeps for the named registered projects whose newest build of the
// head failed: the build's status and each failed phase with its status and context messages. It is provider
// and repository output, returned as read; the control service redacts and bounds it before anyone sees it.
// A project whose build cannot be read gives no text.
func ciFailures(ctx context.Context, open opener, repository string, pull *cstore.RemotePull, names []string) ([]source.CIFailure, error) {
	if !commitID.MatchString(pull.HeadSHA) {
		return []source.CIFailure{}, nil
	}
	failures := []source.CIFailure{}
	err := open(ctx, func(ctx context.Context, s *session) error {
		client := s.codebuild()
		if client == nil {
			return nil
		}
		since := committedAt(ctx, s, repository, pull.HeadSHA)
		// Only projects named by the pull request's required checks are read.
		registered := map[string]bool{}
		for _, check := range pull.Checks {
			registered[check.Name] = true
		}
		for _, name := range names {
			if !registered[name] {
				continue
			}
			build, outcome, err := newestBuild(ctx, client, name, pull.HeadSHA, since)
			if err != nil || outcome != buildFound || !slices.Contains(failedBuild, build.BuildStatus) {
				continue
			}
			parts := []string{name + " " + string(build.BuildStatus)}
			for _, phase := range build.Phases {
				if phase.PhaseStatus == "" || phase.PhaseStatus == "SUCCEEDED" {
					continue
				}
				parts = append(parts, string(phase.PhaseType)+" "+string(phase.PhaseStatus))
				for _, context := range phase.Contexts {
					if aws.ToString(context.Message) != "" || aws.ToString(context.StatusCode) != "" {
						parts = append(parts, jsjson.Trim(aws.ToString(context.StatusCode)+" "+aws.ToString(context.Message)))
					}
				}
			}
			failures = append(failures, source.CIFailure{Name: name, Text: strings.Join(parts, "\n")})
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return failures, nil
}

// rerunChecks starts the registered CodeBuild projects again for the exact head; each project builds that
// commit. Only projects named by the pull request's required checks are started, each right after authorize.
func rerunChecks(ctx context.Context, open opener, pull *cstore.RemotePull, names []string, authorize source.Authorize) ([]string, error) {
	if !commitID.MatchString(pull.HeadSHA) {
		return nil, domain.NewError(domain.InvalidInput)
	}
	rerun := []string{}
	err := open(ctx, func(ctx context.Context, s *session) error {
		client := s.codebuild()
		if client == nil {
			return domain.NewError(domain.NotReady)
		}
		required := map[string]bool{}
		for _, check := range pull.Checks {
			required[check.Name] = true
		}
		for _, name := range names {
			if !required[name] {
				continue
			}
			if err := authorize(ctx); err != nil {
				return err
			}
			if _, err := client.StartBuild(ctx, &codebuild.StartBuildInput{ProjectName: aws.String(name), SourceVersion: aws.String(pull.HeadSHA)}); err != nil {
				// The start is sent once and its failure is not a mapped category; no provider text is kept.
				return errStartBuild
			}
			rerun = append(rerun, name)
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return rerun, nil
}

func unique(values []string) []string {
	out := []string{}
	for _, v := range values {
		if !slices.Contains(out, v) {
			out = append(out, v)
		}
	}
	return out
}
