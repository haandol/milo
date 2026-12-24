package app

import (
	"errors"
	"net/http"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
	"github.com/haandol/milo/server/internal/runtime/task"
)

// Error is a runtime failure with the runtime contract's error code. Failure names the readiness step a probe
// failed at, never its output. Its message is the code alone.
type Error struct {
	Code    contract.RuntimeError
	Failure *contract.ProbeFailure
}

func (e *Error) Error() string { return string(e.Code) }

func fail(code contract.RuntimeError) error { return &Error{Code: code} }

// runtimeErrors are the runtime contract's error codes.
var runtimeErrors = map[contract.RuntimeError]bool{
	contract.Unauthenticated: true, contract.InvalidInput: true, contract.Conflict: true, contract.RuntimeErrorNotFound: true,
	contract.RuntimeErrorNotReady: true, contract.ToolUnavailable: true, contract.RuntimeErrorBudgetExhausted: true,
	contract.RuntimeErrorCancelled: true, contract.ProviderUnavailable: true,
	contract.RuntimeErrorOutcomeUnknown: true, contract.InternalError: true,
}

// codeOf is err's runtime error code when it is a failure the runtime or one of its parts reported with one,
// and fallback otherwise. Provider errors, URLs, command output and validation details never become a code.
func codeOf(err error, fallback contract.RuntimeError) contract.RuntimeError {
	var own *Error
	var worker *task.Error
	var isolation *sandbox.Error
	var public *domain.Error
	switch {
	case err == nil:
		return fallback
	case errors.As(err, &own):
		return own.Code
	case errors.As(err, &worker):
		return worker.Code
	case errors.As(err, &isolation):
		return isolation.Code
	case errors.As(err, &public) && runtimeErrors[contract.RuntimeError(public.Code)]:
		return contract.RuntimeError(public.Code)
	}
	return fallback
}

// failureOf is the readiness step err names, if any.
func failureOf(err error) *contract.ProbeFailure {
	var own *Error
	var isolation *sandbox.Error
	switch {
	case errors.As(err, &own):
		return own.Failure
	case errors.As(err, &isolation):
		return isolation.Failure
	}
	return nil
}

// httpStatus is the status a control failure answers with: malformed input 400, no such job 404, a refusal the
// caller can reconcile 409, and anything else 503.
func httpStatus(code contract.RuntimeError) int {
	switch code {
	case contract.InvalidInput:
		return http.StatusBadRequest
	case contract.RuntimeErrorNotFound:
		return http.StatusNotFound
	case contract.Conflict, contract.RuntimeErrorNotReady, contract.RuntimeErrorOutcomeUnknown:
		return http.StatusConflict
	}
	return http.StatusServiceUnavailable
}
