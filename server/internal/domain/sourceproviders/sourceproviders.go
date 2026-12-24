// Package sourceproviders holds the rules of the source providers a project connects: which take new work,
// which have pull request labels, the commit limits a change is split by, and the shapes of a CodeCommit origin
// and of a role delegation.
package sourceproviders

import (
	"regexp"
	"slices"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// ActiveProviders are the providers new connections and repository work use; GitLab history stays readable.
var ActiveProviders = []cstore.Provider{cstore.ProviderGithub, cstore.Codecommit}

// Active reports whether the provider takes new connections and repository work.
func Active(provider cstore.Provider) bool { return slices.Contains(ActiveProviders, provider) }

// SupportsLabels reports whether the provider has pull request labels. Without them Milo shows review tiers in
// a pull request comment only.
func SupportsLabels(provider cstore.Provider) bool { return provider == cstore.ProviderGithub }

const (
	// CodeCommitCommitFiles is how many file entries CodeCommit takes at most in one commit made through its API.
	CodeCommitCommitFiles = 100
	// CodeCommitCommitFileBytes is how many bytes of one file CodeCommit takes at most in a commit made through
	// its API.
	CodeCommitCommitFileBytes = 6 * 1024 * 1024
)

// Limits are the limits of one commit the provider takes that the work's analysis splits a change by.
type Limits struct {
	// CommitFiles is how many changed files one commit holds at most.
	CommitFiles int
}

// CommitLimits are the provider's commit limits, or nil for a provider without a file limit per commit.
func CommitLimits(provider cstore.Provider) *Limits {
	if provider == cstore.Codecommit {
		return &Limits{CommitFiles: CodeCommitCommitFiles}
	}
	return nil
}

var (
	// CodeCommitOrigin matches a CodeCommit API origin and captures its Region.
	CodeCommitOrigin = regexp.MustCompile(`^https://codecommit\.([a-z]{2}(?:-[a-z]+)+-\d)\.amazonaws\.com$`)
	// RoleARN matches the IAM role a role delegation names. CodeCommit stores no long-lived key: the credential
	// names a role the API and the control steps may assume.
	RoleARN = regexp.MustCompile(`^arn:aws(?:-[a-z]+)*:iam::\d{12}:role/[\w+=,.@/-]{1,512}$`)
	// ExternalID matches a role delegation's external ID: 8 to 1224 of word characters and +=,.@:/-. It is a
	// secret, kept out of every model input and screen by redaction, which only recognizes values of at least
	// eight characters; a shorter one could not be kept out, so it is refused before any provider call.
	ExternalID = externalID{}
)

// externalIDCharacters are the characters of an external ID; RE2 bounds a repetition at 1000, so the length is
// judged apart.
var externalIDCharacters = regexp.MustCompile(`^[\w+=,.@:/-]*$`)

type externalID struct{}

// MatchString reports whether text is an external ID.
func (externalID) MatchString(text string) bool {
	return len(text) >= 8 && len(text) <= 1224 && externalIDCharacters.MatchString(text)
}
