package observabilitydomain

import (
	"strings"
	"time"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// CanaryBoundMS is how long after its request was made a factory canary has to pass: a request's default 240
// active minutes, plus two hours for the waits active time leaves out (the concurrency queue, external CI and
// infrastructure retries at most five minutes apart). It is shorter than a day, so each day's canary is judged
// before the next one starts.
const CanaryBoundMS = 6 * 60 * 60 * 1000

// CanaryStartGraceMS is how long into a UTC day the day's canary may still be missing before that counts as a
// failure to start.
const CanaryStartGraceMS = 15 * 60 * 1000

const dayMS = 24 * 60 * 60 * 1000

// CanaryDay is the UTC day (YYYY-MM-DD) of an instant in milliseconds since the epoch.
func CanaryDay(at int64) string { return time.UnixMilli(at).UTC().Format(time.DateOnly) }

// canaryDayStart is when the UTC day of an instant began, in milliseconds since the epoch.
func canaryDayStart(at int64) int64 { return at - ((at%dayMS)+dayMS)%dayMS }

// CanaryTitlePrefix starts the title of every canary request, and so of its pull request.
const CanaryTitlePrefix = "팩토리 카나리 · "

// CanaryRequest is the fixed canary request of a day: the same title and body in every installation and
// repository, only the day changes. It asks for a one-line file and the test that checks it, a small bug fix the
// project's normal path turns into a pull request.
func CanaryRequest(day string) (title, body string) {
	file := "milo-canary/" + day + ".txt"
	line := "milo canary " + day
	body = strings.Join([]string{
		"이 요청은 Milo 팩토리 카나리입니다. 운영자가 팩토리가 요청을 등록 검사를 통과한 PR로 바꾸는지 매일 확인하려고 Milo가 만듭니다. " +
			"PR은 확인 뒤 병합하지 않고 닫습니다.",
		"",
		"비즈니스 의도: 팩토리가 작은 버그 수정을 요청부터 검사를 통과한 PR까지 처리하는지 매일 확인한다.",
		"",
		"목표(버그): 저장소 루트의 `" + file + "` 파일이 없어 오늘의 카나리 기록을 읽지 못한다. 이 파일이 정확히 한 줄 `" + line +
			"`을 담게 고친다.",
		"",
		"성공 조건: 저장소가 이미 쓰는 테스트 방식으로 그 파일이 있고 내용이 그 한 줄인지 확인하는 테스트를 더하고, 등록 검사가 모두 통과한다.",
		"",
		"범위: 그 파일과 그 테스트만 더한다. 다른 파일, 의존성, CI·검사 설정은 바꾸지 않는다.",
	}, "\n")
	return CanaryTitlePrefix + day, body
}

// CanaryPassed reports whether a pull request of the canary's request passes it: open, not a draft, every
// registered check passed on its current head, and, when the project requires external CI, that CI passed for
// exactly the head and target. Review tiers, approvals and merging are no part of it.
func CanaryPassed(pull *cstore.PullsClass, requiredCI []string) bool {
	remote := &pull.Remote
	if remote.State != cstore.Open || remote.Draft || !pull.DevelopmentPassed || pull.TestedHeadSHA == nil ||
		*pull.TestedHeadSHA != remote.HeadSHA {
		return false
	}
	return len(requiredCI) == 0 || domain.ExternalChecksPassed(requiredCI, remote)
}

// CanaryFailing is the canary's alarm gauge at now from the canary project's requests: 1 when the latest canary
// with an outcome failed — a running one whose deadline came counts as failed, even before its judgment is
// recorded — or when the day's canary is still missing CanaryStartGraceMS into the day; 0 otherwise.
func CanaryFailing(requests []*cstore.WorkRequest, now int64) float64 {
	today := CanaryDay(now)
	started := false
	latestDay, failed := "", false
	for _, request := range requests {
		canary := request.Canary
		if canary == nil {
			continue
		}
		started = started || canary.Day == today
		outcome := canary.Outcome
		if outcome == cstore.WorkRequestCanaryOutcomeRunning && float64(now) >= canary.Deadline {
			outcome = cstore.WorkRequestCanaryOutcomeFailed
		}
		if outcome != cstore.WorkRequestCanaryOutcomeRunning && canary.Day > latestDay {
			latestDay, failed = canary.Day, outcome == cstore.WorkRequestCanaryOutcomeFailed
		}
	}
	if (!started && now-canaryDayStart(now) >= CanaryStartGraceMS) || failed {
		return 1
	}
	return 0
}
