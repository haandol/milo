// Package runsdomain holds the run feature's pure rules: what a run's rounds record, the usage and rate-limit
// windows a round adds and the reasons and questions a candidate's judgment gives.
package runsdomain

import (
	"strconv"
	"strings"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
)

// MissingTestReason is why a build that changes behavior without adding a test of it is built again.
const MissingTestReason = "바뀌는 동작을 검사하는 새 테스트 파일이 없습니다. 기준 커밋에 없던 테스트 파일에 그 동작의 테스트를 추가해야 합니다."

// RepeatedFailureReason is why a run stops building after the same failure repeated.
var RepeatedFailureReason = "같은 실패가 " + strconv.Itoa(domain.RepeatedFailureRounds) + "라운드 연속 반복되어 다시 빌드하지 않습니다."

// HarnessFiles are the harness files a baseline reads.
var HarnessFiles = []string{"AGENTS.md", "DESIGN.md", "docs/adr/.mapping.json"}

// GuidanceFiles are the files that guide development in a repository.
var GuidanceFiles = []string{"AGENTS.md", "docs/development.md"}

// IsHarnessPath reports whether a baseline candidate may propose the file: AGENTS.md, DESIGN.md,
// docs/development.md, .codex/config.toml or a file under docs/adr/. Business code, CI and other settings
// stay untouched. A path is matched whole; a line terminator (\n, \r, U+2028, U+2029) after docs/adr/ never
// matches, as the pattern's `.` reads it.
func IsHarnessPath(path string) bool {
	switch path {
	case "AGENTS.md", "DESIGN.md", "docs/development.md", ".codex/config.toml":
		return true
	}
	rest, ok := strings.CutPrefix(path, "docs/adr/")
	return ok && !strings.ContainsAny(rest, "\n\r\u2028\u2029")
}

// UnstatedQuestion is the question a clarification carries when the analysis named none.
const UnstatedQuestion = "분석이 확인할 질문을 남기지 않았습니다. 요청이 기존 계약의 수정인지 새 결정이 필요한 변경인지, 영향을 받는 업무와 기대하는 결과를 확인해 주세요."

// FixedScenariosChanged is why a re-analysis of a ticket's reviewed content waits: it did not keep the
// success conditions the review fixed.
const FixedScenariosChanged = "티켓 리뷰가 정한 필수 업무 시나리오와 검사 방법을 바꾸지 않고 다시 분석해야 합니다. 바꿔야 하면 티켓 본문을 고치고, 리뷰됨 라벨이 있으면 떼어 다시 리뷰받아 주세요."

// OtherRepositoryQuestion is the question asked when the request also needs a repository the connected
// project does not contain; it names the repository by its first 500 UTF-16 code units.
func OtherRepositoryQuestion(repository string) string {
	return "요청이 연결한 프로젝트 밖의 저장소도 필요로 합니다. 이 프로젝트에서 처리할 범위와 다른 저장소의 작업을 어떻게 나눌지 확인해 주세요: " +
		js.PrefixUTF16(repository, 500)
}

// PhaseWorkIDs is how many accepted plan and evaluation executions a run keeps, so a later step never follows
// one again.
const PhaseWorkIDs = 10

// Consumed is the run's record of the plan or evaluation execution whose result it accepts now: its accepted
// executions with workID last, the latest PhaseWorkIDs of them. Without a work id the record does not change
// (false).
func Consumed(phaseWorkIDs []string, workID string) ([]string, bool) {
	if workID == "" {
		return nil, false
	}
	ids := append(append([]string{}, phaseWorkIDs...), workID)
	if len(ids) > PhaseWorkIDs {
		ids = ids[len(ids)-PhaseWorkIDs:]
	}
	return ids, true
}
