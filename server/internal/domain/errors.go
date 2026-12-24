package domain

import "errors"

// Code is the fixed category of a public failure. A failure never carries a provider payload or a credential,
// only one of these categories and its fixed message.
type Code string

// The categories of public failures.
const (
	Unauthenticated     Code = "unauthenticated"
	Forbidden           Code = "forbidden"
	NotFound            Code = "not_found"
	Conflict            Code = "conflict"
	InvalidInput        Code = "invalid_input"
	NotReady            Code = "not_ready"
	BudgetExhausted     Code = "budget_exhausted"
	ProviderUnavailable Code = "provider_unavailable"
	ProviderDenied      Code = "provider_denied"
	OutcomeUnknown      Code = "outcome_unknown"
	ToolUnavailable     Code = "tool_unavailable"
	Cancelled           Code = "cancelled"
	InternalError       Code = "internal_error"
)

// Codes lists every failure category.
var Codes = [...]Code{
	Unauthenticated, Forbidden, NotFound, Conflict, InvalidInput, NotReady, BudgetExhausted,
	ProviderUnavailable, ProviderDenied, OutcomeUnknown, ToolUnavailable, Cancelled, InternalError,
}

var messages = map[Code]string{
	Unauthenticated:     "로그인이 필요합니다.",
	Forbidden:           "이 작업을 수행할 현재 권한이 없습니다.",
	NotFound:            "요청한 항목을 찾을 수 없습니다.",
	Conflict:            "검토한 이후 내용이 변경되었습니다. 현재 개정을 확인해 주세요.",
	InvalidInput:        "입력 형식이나 범위를 확인해 주세요.",
	NotReady:            "필요한 준비 또는 확인이 완료되지 않았습니다.",
	BudgetExhausted:     "이 실행의 시간 또는 반복 한도를 모두 사용했습니다.",
	ProviderUnavailable: "외부 서비스의 결과를 확인할 수 없습니다.",
	ProviderDenied:      "외부 서비스 접근 권한을 확인해 주세요.",
	OutcomeUnknown:      "외부 동작의 실제 결과를 확인하고 있습니다. 같은 쓰기를 반복하지 않습니다.",
	ToolUnavailable:     "필요한 실행 도구 또는 인증 설정을 확인해 주세요.",
	Cancelled:           "실행이 중단되었습니다.",
	InternalError:       "작업을 완료하지 못했습니다. 저장된 상태를 확인해 주세요.",
}

var statuses = map[Code]int{
	Unauthenticated:     401,
	Forbidden:           403,
	NotFound:            404,
	Conflict:            409,
	InvalidInput:        400,
	NotReady:            409,
	BudgetExhausted:     409,
	ProviderUnavailable: 502,
	ProviderDenied:      403,
	OutcomeUnknown:      409,
	ToolUnavailable:     503,
	Cancelled:           409,
	InternalError:       500,
}

// Message is the fixed text people read for a failure of this category.
func (c Code) Message() string { return messages[c] }

// Status is the HTTP status a failure of this category answers with.
func (c Code) Status() int { return statuses[c] }

// Error is a public failure: a fixed category whose text is the category's message, never a provider payload
// or a credential.
type Error struct {
	Code Code
}

// NewError returns the public failure of the category.
func NewError(code Code) *Error { return &Error{Code: code} }

func (e *Error) Error() string { return e.Code.Message() }

// Safe returns err's public failure when it is one (or wraps one), and an internal error otherwise, so no
// other failure's text reaches people.
func Safe(err error) *Error {
	var public *Error
	if errors.As(err, &public) {
		return public
	}
	return NewError(InternalError)
}

// invariant returns the public failure of the category unless the condition holds.
func invariant(condition bool, code Code) error {
	if condition {
		return nil
	}
	return NewError(code)
}

// ModelOutputRejectedStage is the stage of work that ended on a model answer the control service refused as
// malformed (see ModelOutputRejected).
const ModelOutputRejectedStage = "model_output_rejected"

// ReviewUnverifiedStage is the stage of a ticket review that ended without a verdict because only Milo's own
// causes were left open (see ModelOutputRejected.Unverified).
const ReviewUnverifiedStage = "review_unverified"

// ModelOutputRejected is a model answer the control service refuses as malformed, such as a ticket review report
// that is missing or contradicts itself. Nothing of it is recorded — never a verdict — and the work that got it
// ends failed in ModelOutputRejectedStage; a later attempt draws on the same cumulative limits. It is an
// invalid_input failure.
//
// A ticket review whose only open points are Milo's own causes (fixed inputs that changed while it ran, evidence
// the control service could not confirm, a business model not adopted) is refused the same way, never as the
// requester's verdict: Unverified names those causes, and the work ends failed in ReviewUnverifiedStage instead.
type ModelOutputRejected struct {
	Unverified []string
}

func (*ModelOutputRejected) Error() string { return InvalidInput.Message() }

// Unwrap is the public failure the refusal is.
func (*ModelOutputRejected) Unwrap() error { return NewError(InvalidInput) }

// WriteContention is a canonical write that lost every attempt to other writers: nothing of it was stored, and
// nothing it read is known to have changed. Callers and people see a conflict, but it says nothing about the work
// the write belonged to, so it is never recorded as why work ended; the same write is made again later.
type WriteContention struct{}

func (*WriteContention) Error() string { return Conflict.Message() }

// Unwrap is the public failure the contention is.
func (*WriteContention) Unwrap() error { return NewError(Conflict) }

// Contended reports whether err is a canonical write lost to contention (see WriteContention).
func Contended(err error) bool {
	var contention *WriteContention
	return errors.As(err, &contention)
}

// CommitLimitReason is why a publication past the source provider's commit limits was not delivered, as the
// run shows it.
const CommitLimitReason = "변경 파일이 공급자의 커밋 한도(파일 100개, 파일당 6MB)를 넘어 게시하지 않았습니다. 요청을 나눠 주세요."

// SnapshotTooLargeStage is the stage of work that ended because its repository snapshot does not fit the work
// input even with every binary file's content left out (see SnapshotTooLarge).
const SnapshotTooLargeStage = "snapshot_too_large"

// SnapshotTooLargeReason is why such work ended, as the run shows it.
const SnapshotTooLargeReason = "저장소의 텍스트 파일만으로 작업 입력의 스냅샷 한도(48 MiB)를 넘어 작업을 시작하지 않았습니다. " +
	"생성물이나 큰 텍스트 파일을 추적에서 빼거나 저장소를 나눠 주세요."

// SnapshotTooLarge is a repository commit whose snapshot exceeds the snapshot limit with only its text files'
// content: no snapshot is made, and work that needs it ends failed in SnapshotTooLargeStage instead of being
// retried, since reading the same commit again answers the same. It is an invalid_input failure.
type SnapshotTooLarge struct{}

func (*SnapshotTooLarge) Error() string { return InvalidInput.Message() }

// Unwrap is the public failure the refusal is.
func (*SnapshotTooLarge) Unwrap() error { return NewError(InvalidInput) }
