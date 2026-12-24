package codecommit

import (
	"context"
	"errors"
	"math/rand/v2"
	"regexp"
	"slices"
	"time"

	"github.com/aws/smithy-go"
	"github.com/aws/smithy-go/middleware"

	"github.com/haandol/milo/server/internal/awssdk"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/source"
	"github.com/haandol/milo/server/internal/domain"
)

// commitID matches a CodeCommit commit id.
var commitID = regexp.MustCompile(`^[a-f0-9]{40}$`)

// denied are the AWS error names of a refused credential or permission.
var denied = []string{
	"AccessDenied",
	"AccessDeniedException",
	"UnrecognizedClientException",
	"InvalidClientTokenId",
	"ExpiredToken",
	"ExpiredTokenException",
	"EncryptionKeyAccessDeniedException",
	"EncryptionKeyDisabledException",
}

// conflicting are the names of a write the repository refused because what it was based on moved.
var conflicting = []string{
	"ParentCommitIdOutdatedException",
	"BranchNameExistsException",
	"TipOfSourceReferenceIsDifferentException",
	"PullRequestAlreadyClosedException",
	"ManualMergeRequiredException",
	"PullRequestApprovalRulesNotSatisfiedException",
	"IdempotencyParameterMismatchException",
	"NoChangeException",
}

// limitRefused are the names of a commit CodeCommit refused for its own limits: validated and rejected, so
// nothing was written. Such a refusal is certain, unlike a lost or unexplained answer.
var limitRefused = []string{
	"MaximumFileEntriesExceededException",
	"FileContentSizeLimitExceededException",
	"MaximumFileContentToLoadExceededException",
}

// throttled are the throttling answers of a read; a read changes nothing, so it is sent again.
var throttled = []string{"ThrottlingException", "TooManyRequestsException", "RequestLimitExceeded"}

const (
	// readAttempts is how many times one read is sent at most.
	readAttempts = 4
	// readRetry is the longest first wait before a read is sent again; each further wait may double.
	readRetry = 250 * time.Millisecond
)

// errorName is the AWS error code of a service answer, and "" for any other failure.
func errorName(err error) string {
	var api smithy.APIError
	if errors.As(err, &api) {
		return api.ErrorCode()
	}
	return ""
}

// failure maps a provider failure to its fixed category; provider payloads never cross this boundary. A
// public failure stays as it is.
func failure(err error, mutating bool) error {
	var public *domain.Error
	if errors.As(err, &public) {
		return err
	}
	name := errorName(err)
	switch {
	case slices.Contains(denied, name):
		return domain.NewError(domain.ProviderDenied)
	case mutating && slices.Contains(conflicting, name):
		return domain.NewError(domain.Conflict)
	case mutating && slices.Contains(limitRefused, name):
		return &source.CommitLimitExceeded{}
	case mutating:
		return domain.NewError(domain.OutcomeUnknown)
	}
	return domain.NewError(domain.ProviderUnavailable)
}

// wait sleeps before a throttled read is sent again; tests replace it.
var wait = func(ctx context.Context, d time.Duration) error {
	timer := time.NewTimer(d)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-timer.C:
		return nil
	}
}

// read sends a read with its own time limit. A failure named in missing answers found false; every other
// failure is a fixed category. A throttled read is sent again after a random wait that grows with each
// attempt, so concurrent reads do not retry together; writes never go through here and are sent exactly once.
func read[T any](ctx context.Context, call func(context.Context) (T, error), missing ...string) (value T, found bool, err error) {
	for attempt := 1; ; attempt++ {
		value, err = timed(ctx, call)
		if err == nil {
			return value, true, nil
		}
		name := errorName(err)
		if name != "" && slices.Contains(missing, name) {
			var zero T
			return zero, false, nil
		}
		if !slices.Contains(throttled, name) || attempt >= readAttempts {
			var zero T
			return zero, false, failure(err, false)
		}
		delay := time.Duration(rand.Float64() * float64(readRetry) * float64(int(1)<<(attempt-1)))
		if werr := wait(ctx, delay); werr != nil {
			var zero T
			return zero, false, failure(werr, false)
		}
	}
}

// timed sends one call that ends after the provider time limit, or sooner when ctx ends.
func timed[T any](ctx context.Context, call func(context.Context) (T, error)) (T, error) {
	ctx, cancel := providerhttp.Bounded(ctx)
	defer cancel()
	return call(ctx)
}

// sentByRead are the API options of every AWS client the adapter makes (see awssdk.SendByRead).
var sentByRead = []func(*middleware.Stack) error{awssdk.SendByRead}
