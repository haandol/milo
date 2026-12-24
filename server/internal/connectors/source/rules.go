package source

import (
	"errors"
	"regexp"
	"strings"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// CommitLimitExceeded is a commit the source provider takes past its limits, files per commit or bytes per
// file, refused before it was written or by the provider itself. Nothing of the commit was written, so the
// refusal is certain: it is never an unknown outcome. Its public category is invalid_input.
type CommitLimitExceeded struct{}

func (*CommitLimitExceeded) Error() string { return domain.InvalidInput.Message() }

// Unwrap is the public failure the refusal is shown as.
func (*CommitLimitExceeded) Unwrap() error { return domain.NewError(domain.InvalidInput) }

// IsCommitLimitExceeded reports whether err is (or wraps) a CommitLimitExceeded.
func IsCommitLimitExceeded(err error) bool {
	var limit *CommitLimitExceeded
	return errors.As(err, &limit)
}

// ErrPath is a repository path that is not the contract's relative path. It is not a public failure
// category, so it reaches people only as an internal error.
var ErrPath = errors.New("source: not a relative repository path")

// CheckPath accepts a relative repository path: 1 to 2000 UTF-16 code units, not absolute, no backslash, no
// empty, `.` or `..` segment and no control character.
func CheckPath(path string) error {
	n := jsjson.Length(path)
	if n < 1 || n > 2000 || strings.HasPrefix(path, "/") || strings.Contains(path, `\`) {
		return ErrPath
	}
	for _, part := range strings.Split(path, "/") {
		if part == "" || part == "." || part == ".." {
			return ErrPath
		}
	}
	for i := 0; i < len(path); i++ {
		if path[i] < 32 {
			return ErrPath
		}
	}
	return nil
}

// SHA matches a full Git object id (SHA-1 or SHA-256).
var SHA = regexp.MustCompile(`^[a-f0-9]{40,64}$`)

// Digits matches a provider's numeric id.
var Digits = regexp.MustCompile(`^\d+$`)

// MiloBranch matches the branches Milo publishes to.
var MiloBranch = regexp.MustCompile(`^milo/[a-zA-Z0-9-]+$`)

// SameHead reports whether two expected heads agree: both absent, or both present and equal.
func SameHead(a, b *string) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return *a == *b
}

// Ptr returns a pointer to v.
func Ptr[T any](v T) *T { return &v }
