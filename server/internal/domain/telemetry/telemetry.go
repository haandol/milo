// Package telemetry holds the names of the OpenTelemetry metrics Milo exports about its own work and the
// CloudWatch alarm metrics its operational alarms watch, which it writes as Embedded Metric Format lines. Every
// attribute of them is a fixed identifier or a value from a closed set: no request text, person, repository
// content, secret, model output or provider error ever becomes one. Export is evidence for operators only and
// never gates work.
package telemetry

import (
	"crypto/sha256"
	"encoding/hex"

	"github.com/haandol/milo/server/internal/jsjson"
)

// The metrics Milo exports about its own work.
const (
	// MetricInFlight (gauge): runs queued, running or awaiting an external result now.
	MetricInFlight = "milo.factory.in_flight"
	// MetricAwaitingHuman (gauge): runs awaiting a user's confirmation, requests awaiting a decision or
	// clarification, and open pull requests awaiting review, short of reviewers, or whose current head's failing
	// required CI or target-branch integration Milo left to people.
	MetricAwaitingHuman = "milo.factory.awaiting_human"
	// MetricMerged (delta sum): Milo pull requests observed as merged.
	MetricMerged = "milo.pulls.merged"
	// MetricFirstRound (delta sum): code-modification runs, once each when their first round ended, by whether
	// it passed every check.
	MetricFirstRound = "milo.runs.first_round"
	// MetricFinished (delta sum): run ends by kind and outcome, each counted once by the write that records it,
	// whichever path ends the run; a resumed run that ends again counts again.
	MetricFinished = "milo.runs.finished"
	// MetricFlakyCI (delta sum): required CI Milo recorded flaky on a pull request's head, once per record.
	MetricFlakyCI = "milo.ci.flaky"
	// MetricSpans (delta sum): run spans Milo exported.
	MetricSpans = "milo.spans.exported"
)

// RunTraceID is a run's trace, 32 lowercase hex digits: its execution spans and its rounds' agent traces share
// it, and its operational log lines name it, so a run's logs and traces find each other.
func RunTraceID(runID string) string {
	sum := sha256.Sum256(jsjson.MustStringify(jsjson.Obj("trace", runID)))
	return hex.EncodeToString(sum[:])[:32]
}

// RunRootSpanID is the span of a run's root, 16 lowercase hex digits of the run's id alone, so every process
// names the same root: its execution segments' spans and its rounds' agent spans are its children.
func RunRootSpanID(runID string) string {
	sum := sha256.Sum256(jsjson.MustStringify(jsjson.Obj("root", runID)))
	return hex.EncodeToString(sum[:])[:16]
}
