// Package uitest runs one side (the base or the candidate) of a UI test report: the side's application, its
// seed and headless Chromium in one isolated command, and the declared steps of each test driven from the
// runner over the browser's DevTools pipe.
//
// The report is review evidence only. Nothing here fails an evaluation: a side that cannot start, a step that
// fails and a browser that misbehaves are results, and only an unconfirmed process end is an error. The
// application, the seed and the browser share one isolation, so every byte the browser sends is untrusted.
// No account value leaves a side: the logs, the observed texts and the page addresses it returns name the
// accounts by placeholder (domain.WithoutAccountValues).
package uitest

import (
	"context"
	"errors"
	"os"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/cdp"
	"github.com/haandol/milo/server/internal/runtime/process"
	"github.com/haandol/milo/server/internal/runtime/sandbox"
)

// The step time limits: a step that looks for its target waits up to StepWait, a waitFor step up to
// WaitForLimit, and a navigation up to LoadLimit for its page's load. SideSteps is the most a side's steps take
// together; BrowserStart is how long the browser has to answer once the seed ended.
const (
	StepWait     = 5 * time.Second
	WaitForLimit = 10 * time.Second
	LoadLimit    = 15 * time.Second
	SideSteps    = 5 * time.Minute
	BrowserStart = 30 * time.Second
)

// The size in CSS pixels of the page every test runs in, as the probe writer is told.
const (
	ViewportWidth  = 1280
	ViewportHeight = 800
)

// ReadySeconds is how long a side's application has for its port unless the preview names a time, as for a
// preview.
const ReadySeconds = 30

// maxMessage bounds one message of the browser: room for the largest capture in base64.
const maxMessage = 4 << 20

// The bounds of the texts a side returns, as the runtime contract bounds them.
const (
	logMax      = 2000
	browserMax  = 200
	observedMax = 500
	pathMax     = 500
)

// Why a side did not run, or stopped.
const (
	ReasonNotReady      = "not_ready"
	ReasonSeedFailed    = "seed_failed"
	ReasonSeedTimedOut  = "seed_timed_out"
	ReasonBrowserFailed = "browser_failed"
	ReasonTimedOut      = "timed_out"
	ReasonTimeExhausted = "time_exhausted"
)

// The status of a test or a step, and why a test did not pass.
const (
	StatusPassed  = "passed"
	StatusFailed  = "failed"
	StatusNotRun  = "not_run"
	StatusSkipped = "skipped"

	TestSideNotRun     = "side_not_run"
	TestTimeExhausted  = "time_exhausted"
	TestLoginFailed    = "login_failed"
	PhaseLogin         = "login"
	PhaseTest          = "test"
	ShotCaptured       = "captured"
	ShotOmitted        = "omitted"
	ShotFailed         = "failed"
	FailureNotFound    = "not_found"
	FailureAmbiguous   = "ambiguous"
	FailureTimeout     = "timeout"
	FailureMismatch    = "mismatch"
	FailureNavigation  = "navigation"
	FailureUnavailable = "unavailable"
)

// Launch is how a side starts its application and seeds it: the preview's command, port and ready seconds,
// and the UI test's seed, seed time limit, accounts and declared login.
type Launch struct {
	Command      []string
	Port         int64
	ReadySeconds int64
	Seed         []string
	SeedSeconds  int64
	Accounts     []domain.UIAccountValue
	Login        *contract.FactorySettingsUITestLogin
	// Browser is the browser executable, BrowserExecutable when empty.
	Browser string
}

// normalized fills the default ready and seed seconds and the default browser.
func (l Launch) normalized() Launch {
	if l.Browser == "" {
		l.Browser = BrowserExecutable
	}
	if l.ReadySeconds <= 0 {
		l.ReadySeconds = ReadySeconds
	}
	if l.SeedSeconds <= 0 {
		l.SeedSeconds = domain.UITestSeedSeconds.Default
	}
	return l
}

// Commander runs a command in the task session's isolation; the runner's isolation is one.
type Commander interface {
	Command(ctx context.Context, workspace string, command []string, opts sandbox.CommandOptions) (process.Result, error)
}

// Side is what one side of a UI test report ran. Tests has one run per test, in order. Shots are the captured
// PNGs by their sha256 digest in hex, which the steps' screens name.
type Side struct {
	Ran     bool              `json:"ran"`
	Reason  string            `json:"reason,omitempty"`
	Log     string            `json:"log"`
	Browser string            `json:"browser,omitempty"`
	Tests   []TestRun         `json:"tests"`
	Shots   map[string][]byte `json:"shots,omitempty"`
}

// TestRun is one test's run on a side: passed, failed (login_failed when the declared login failed) or not
// run (side_not_run, time_exhausted). Steps are the login steps, then the test's own.
type TestRun struct {
	Status string    `json:"status"`
	Reason string    `json:"reason,omitempty"`
	Steps  []StepRun `json:"steps"`
}

// StepRun is one step's result. Observed is what the page showed instead, when that helps a reviewer; it is
// untrusted application text.
type StepRun struct {
	Phase      string   `json:"phase"`
	Status     string   `json:"status"`
	DurationMS int64    `json:"durationMs"`
	Failure    *string  `json:"failure,omitempty"`
	Observed   *string  `json:"observed,omitempty"`
	Screen     *ShotRef `json:"screen,omitempty"`
}

// ShotRef is a step's capture: captured (Digest names it in Side.Shots), omitted (over the size limit) or
// failed. Path is the page's address within the application when it was taken.
type ShotRef struct {
	Status string  `json:"status"`
	Digest *string `json:"digest,omitempty"`
	Path   *string `json:"path,omitempty"`
}

// timing are the time limits and the clock a side runs with; tests shorten them.
type timing struct {
	find, waitFor, load, start, poll, close time.Duration
	now                                     func() time.Time
}

var standard = timing{
	find: StepWait, waitFor: WaitForLimit, load: LoadLimit, start: BrowserStart,
	poll: 100 * time.Millisecond, close: 10 * time.Second, now: time.Now,
}

// RunSide runs tests on one side: the application, seed and browser of l start in workspace in one command
// with only a loopback, the side's dependency cache and tools, and the browser's pipe on descriptors 3 and 4.
// Once the browser answered, each test runs in a browser context of its own, the declared login first for a
// test that names an account. The steps of all tests take at most limit; a test that cannot start in it is
// not run for time_exhausted. The side's time ends with ctx's deadline.
//
// A side that never reached its browser has Ran false and its reason. The error is only an outcome_unknown
// *process.Error, for a command whose end was not confirmed.
func RunSide(ctx context.Context, iso Commander, workspace string, l Launch, tools *sandbox.Tools, tests []contract.UITest, limit time.Duration) (Side, error) {
	return runSide(ctx, iso, workspace, l, tools, tests, limit, standard)
}

type ended struct {
	result process.Result
	err    error
}

func runSide(ctx context.Context, iso Commander, workspace string, l Launch, tools *sandbox.Tools, tests []contract.UITest, limit time.Duration, tm timing) (Side, error) {
	l = l.normalized()
	side := Side{Tests: notRun(tests, TestSideNotRun)}
	start := time.Duration(l.ReadySeconds+l.SeedSeconds)*time.Second + tm.start
	budget := start + limit + tm.close
	if deadline, ok := ctx.Deadline(); ok {
		budget = min(budget, time.Until(deadline))
	}
	if ctx.Err() != nil || budget <= 0 {
		side.Reason = ReasonTimeExhausted
		return side, nil
	}

	cmdR, cmdW, err := os.Pipe()
	if err != nil {
		side.Reason = ReasonBrowserFailed
		return side, nil
	}
	respR, respW, err := os.Pipe()
	if err != nil {
		cmdR.Close()
		cmdW.Close()
		side.Reason = ReasonBrowserFailed
		return side, nil
	}
	commandCtx, stop := context.WithCancel(ctx)
	defer stop()
	done := make(chan ended, 1)
	go func() {
		result, err := iso.Command(commandCtx, workspace, []string{"bash", "-c", Script(l)}, sandbox.CommandOptions{
			Timeout:         budget,
			Loopback:        true,
			Tools:           tools,
			DependencyCache: true,
			Input:           domain.AccountsJSON(l.Accounts),
			ExtraFiles:      []*os.File{cmdR, respW},
		})
		// The command closed its copies of the browser's ends on every path; closing again is harmless, and
		// makes sure the connection sees the end of the browser's replies.
		_ = cmdR.Close()
		_ = respW.Close()
		done <- ended{result, err}
	}()
	conn := cdp.Open(cmdW, respR, maxMessage)
	defer conn.Close()

	startCtx, cancelStart := context.WithTimeout(ctx, start)
	version, err := conn.GetVersion(startCtx)
	cancelStart()
	if err != nil {
		stop()
		conn.Close()
		end := <-done
		if failed := unconfirmed(end); failed != nil {
			return Side{}, failed
		}
		side.Reason = notStarted(ctx, end)
		side.Log = sideLog(end.result, l.Accounts)
		return side, nil
	}

	side.Ran = true
	side.Browser = untrustedEnd(version.Product, l.Accounts)
	side.Shots = map[string][]byte{}
	d := &driver{
		conn:     conn,
		base:     "http://127.0.0.1:" + strconv.FormatInt(l.Port, 10),
		accounts: map[string]domain.UIAccountValue{},
		values:   l.Accounts,
		timing:   tm,
		shots:    side.Shots,
	}
	for _, account := range l.Accounts {
		d.accounts[account.Name] = account
	}
	testsCtx, cancelTests := context.WithTimeout(ctx, limit)
	for i, test := range tests {
		switch {
		case d.lost:
			side.Tests[i] = TestRun{Status: StatusNotRun, Reason: TestSideNotRun, Steps: []StepRun{}}
		case testsCtx.Err() != nil:
			side.Tests[i] = TestRun{Status: StatusNotRun, Reason: TestTimeExhausted, Steps: []StepRun{}}
		default:
			side.Tests[i] = d.test(testsCtx, test, l.Login)
		}
	}
	cancelTests()

	closeCtx, cancelClose := context.WithTimeout(context.WithoutCancel(ctx), tm.close)
	defer cancelClose()
	if !d.lost {
		_ = conn.CloseBrowser(closeCtx)
	}
	var end ended
	select {
	case end = <-done:
	case <-closeCtx.Done():
		stop()
		conn.Close()
		end = <-done
	}
	conn.Close()
	if failed := unconfirmed(end); failed != nil {
		return Side{}, failed
	}
	if d.lost {
		side.Reason = ReasonBrowserFailed
		switch {
		case ctx.Err() != nil:
			side.Reason = ReasonTimeExhausted
		case end.result.TimedOut:
			side.Reason = ReasonTimedOut
		}
	}
	side.Log = sideLog(end.result, l.Accounts)
	return withoutAccountValues(side, l.Accounts), nil
}

// unconfirmed is the outcome_unknown error of a command whose end was not confirmed, and nil otherwise.
func unconfirmed(end ended) error {
	var failed *process.Error
	var isolated *sandbox.Error
	switch {
	case errors.As(end.err, &failed) && failed.Code == contract.RuntimeErrorOutcomeUnknown,
		errors.As(end.err, &isolated) && isolated.Code == contract.RuntimeErrorOutcomeUnknown:
		return end.err
	case end.err == nil && !end.result.Terminated:
		return &process.Error{Code: contract.RuntimeErrorOutcomeUnknown}
	}
	return nil
}

// notStarted is why a side whose browser never answered did not run.
func notStarted(ctx context.Context, end ended) string {
	if end.err != nil {
		var failed *process.Error
		if errors.As(end.err, &failed) && (failed.Code == contract.RuntimeErrorBudgetExhausted || failed.Code == contract.RuntimeErrorCancelled) {
			return ReasonTimeExhausted
		}
		return ReasonBrowserFailed
	}
	if code := end.result.Code; code != nil {
		switch *code {
		case exitNotReady:
			return ReasonNotReady
		case exitSeedFailed:
			return ReasonSeedFailed
		case exitSeedTimedOut:
			return ReasonSeedTimedOut
		}
	}
	// The side's command ends with ctx's deadline at the latest: a side cut by it ran out of the evaluation's
	// time rather than its own.
	switch {
	case ctx.Err() != nil:
		return ReasonTimeExhausted
	case end.result.TimedOut:
		return ReasonTimedOut
	}
	return ReasonBrowserFailed
}

func notRun(tests []contract.UITest, reason string) []TestRun {
	runs := make([]TestRun, len(tests))
	for i := range runs {
		runs[i] = TestRun{Status: StatusNotRun, Reason: reason, Steps: []StepRun{}}
	}
	return runs
}

// sideLog is the tail of the command's output (the seed's, and the script's own errors) with the account
// values replaced, at most logMax bytes. Output the script already cut may start with part of a value, which is
// dropped first (untrustedStart).
func sideLog(result process.Result, accounts []domain.UIAccountValue) string {
	output := result.Stdout
	if len(output) >= seedLogBytes {
		output = untrustedStart(output, accounts)
	}
	text := strings.ToValidUTF8(output+result.Stderr, "\uFFFD")
	return tail(domain.WithoutAccountValues(text, accounts), logMax)
}

// withoutAccountValues replaces the account values in every text of the side and bounds each text by the
// contract's limit afterwards: the browser's name, each observed text and each capture's address. A text is
// cut only once its values are replaced, so a cut never keeps part of a value.
func withoutAccountValues(side Side, accounts []domain.UIAccountValue) Side {
	side.Browser = head(domain.WithoutAccountValues(side.Browser, accounts), browserMax)
	for i := range side.Tests {
		for j := range side.Tests[i].Steps {
			step := &side.Tests[i].Steps[j]
			if step.Observed != nil {
				step.Observed = pointer(head(domain.WithoutAccountValues(*step.Observed, accounts), observedMax))
			}
			if step.Screen != nil && step.Screen.Path != nil {
				step.Screen.Path = pointer(head(domain.WithoutAccountValues(*step.Screen.Path, accounts), pathMax))
			}
		}
	}
	return side
}

// head keeps at most limit characters of text from its start.
func head(text string, limit int) string {
	count := 0
	for i := range text {
		if count == limit {
			return text[:i]
		}
		count++
	}
	return text
}

// tail keeps at most limit bytes of text from its end, starting on a character.
func tail(text string, limit int) string {
	if limit <= 0 {
		return ""
	}
	if len(text) <= limit {
		return text
	}
	start := len(text) - limit
	for start < len(text) && !utf8.RuneStart(text[start]) {
		start++
	}
	return text[start:]
}

func pointer[T any](value T) *T { return &value }
