package uitest

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"strings"
	"time"
	"unicode/utf8"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/runtime/cdp"
)

var pngSignature = []byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n'}

// emulation is the fixed screen and environment every test's page renders with.
var emulation = cdp.Emulation{Width: ViewportWidth, Height: ViewportHeight, DeviceScaleFactor: 1, ReducedMotion: true, Timezone: "UTC", Locale: "en-US"}

// locateMax is the most nodes a target's lookup measures for a box: a page cannot make one lookup ask the
// browser for more.
const locateMax = 50

// untrustedMax bounds a page's text (its accessibility names, its address) before its account values are
// replaced. The replaced text is cut again to the contract's limit, which is far shorter even when every
// value shrinks to its placeholder, so the value the first cut may have split is never in what stays.
const untrustedMax = 256 << 10

// driver drives one side's browser through its tests.
type driver struct {
	conn     *cdp.Conn
	base     string
	accounts map[string]domain.UIAccountValue
	values   []domain.UIAccountValue
	timing   timing
	shots    map[string][]byte
	// lost is set once the connection to the browser ended: no later step or test can run.
	lost bool
}

// page is a test's page: its flattened session and its target.
type page struct{ session, target string }

// planned is one step a test runs.
type planned struct {
	phase string
	step  contract.UIStep
	// load waits for the load a previous click started: the declared login's last step when it declares no
	// success check.
	load bool
	// drain drops the page's earlier load events before a click, so the next step waits for the load the click
	// starts.
	drain bool
}

// outcome is how a step ended: passed when failure is empty.
type outcome struct {
	failure  string
	observed string
	shot     *ShotRef
	// exhausted marks a step the side's time for steps ended in.
	exhausted bool
}

// plan is the steps of test: the declared login with the test's account first, when it names one. It is false
// when the test names an account the side cannot sign in with.
func (d *driver) plan(test contract.UITest, login *contract.FactorySettingsUITestLogin) ([]planned, bool) {
	var steps []planned
	signedIn := true
	if test.Account != nil {
		account := *test.Account
		if _, known := d.accounts[account]; !known || login == nil {
			signedIn = false
		} else {
			username, password := contract.Username, contract.Password
			steps = append(steps,
				planned{phase: PhaseLogin, step: contract.UIStep{Action: contract.Goto, Route: pointer(login.Route)}},
				planned{phase: PhaseLogin, step: contract.UIStep{Action: contract.Fill, Target: pointer(login.Username),
					Value: &contract.UIValue{From: contract.Account, Account: pointer(account), Field: &username}}},
				planned{phase: PhaseLogin, step: contract.UIStep{Action: contract.Fill, Target: pointer(login.Password),
					Value: &contract.UIValue{From: contract.Account, Account: pointer(account), Field: &password}}},
				planned{phase: PhaseLogin, step: contract.UIStep{Action: contract.Click, Target: pointer(login.Submit)}, drain: login.Success == nil},
			)
			if login.Success != nil {
				steps = append(steps, planned{phase: PhaseLogin, step: contract.UIStep{Action: contract.Expect, Assert: login.Success}})
			} else {
				steps = append(steps, planned{phase: PhaseLogin, load: true})
			}
		}
	}
	for _, step := range test.Steps {
		steps = append(steps, planned{phase: PhaseTest, step: step})
	}
	return steps, signedIn
}

// test runs one test in a browser context of its own. The first step that fails is captured and ends the
// test: the steps after it are skipped.
func (d *driver) test(ctx context.Context, test contract.UITest, login *contract.FactorySettingsUITestLogin) TestRun {
	steps, signedIn := d.plan(test, login)
	run := TestRun{Status: StatusPassed, Steps: make([]StepRun, len(steps))}
	for i, s := range steps {
		run.Steps[i] = StepRun{Phase: s.phase, Status: StatusSkipped}
	}
	if !signedIn {
		run.Status, run.Reason = StatusFailed, TestLoginFailed
		return run
	}
	if len(steps) == 0 {
		return run
	}
	end := func(i int, o outcome) {
		switch {
		case o.exhausted:
			run.Status, run.Reason = StatusNotRun, TestTimeExhausted
		case steps[i].phase == PhaseLogin:
			run.Status, run.Reason = StatusFailed, TestLoginFailed
		default:
			run.Status = StatusFailed
		}
	}

	browserContext, p, err := d.open(ctx)
	if browserContext != "" {
		defer d.dispose(browserContext, p.session)
	}
	if err != nil {
		o := d.failed(ctx, err, FailureUnavailable, "")
		run.Steps[0] = d.stepRun(steps[0].phase, o, 0)
		end(0, o)
		return run
	}
	for i, s := range steps {
		began := d.timing.now()
		o := d.run(ctx, p, s)
		if o.failure != "" && !o.exhausted && !d.lost && ctx.Err() == nil {
			o.shot = d.capture(ctx, p)
		}
		run.Steps[i] = d.stepRun(s.phase, o, d.timing.now().Sub(began))
		if o.failure != "" {
			end(i, o)
			break
		}
	}
	return run
}

func (d *driver) stepRun(phase string, o outcome, took time.Duration) StepRun {
	step := StepRun{Phase: phase, Status: StatusPassed, DurationMS: min(max(0, took.Milliseconds()), 600_000), Screen: o.shot}
	if o.failure != "" {
		step.Status = StatusFailed
		step.Failure = pointer(o.failure)
		if o.observed != "" {
			step.Observed = pointer(o.observed)
		}
	}
	return step
}

// open creates a browser context with an empty page, attached and set up with the fixed emulation.
func (d *driver) open(ctx context.Context) (string, page, error) {
	stepCtx, cancel := context.WithTimeout(ctx, d.timing.load)
	defer cancel()
	browserContext, err := d.conn.CreateBrowserContext(stepCtx)
	if err != nil {
		return "", page{}, err
	}
	target, err := d.conn.CreateTarget(stepCtx, browserContext, "about:blank")
	if err != nil {
		return browserContext, page{}, err
	}
	session, err := d.conn.Attach(stepCtx, target)
	if err != nil {
		return browserContext, page{target: target}, err
	}
	p := page{session: session, target: target}
	if err := d.conn.EnablePage(stepCtx, session); err != nil {
		return browserContext, p, err
	}
	return browserContext, p, d.conn.Emulate(stepCtx, session, emulation)
}

// dispose closes a test's browser context, with its cookies and storage, and forgets its session's events.
func (d *driver) dispose(browserContext, session string) {
	if session != "" {
		defer d.conn.Forget(session)
	}
	if d.lost {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), d.timing.find)
	defer cancel()
	if err := d.conn.DisposeBrowserContext(ctx, browserContext); broken(err) {
		d.lost = true
	}
}

// broken reports whether err is the end of the connection to the browser.
func broken(err error) bool { return errors.Is(err, cdp.ErrClosed) || errors.Is(err, cdp.ErrOversized) }

// failed is the outcome of a step that ended with err: unavailable once the connection ended, a timeout that
// exhausts the test once the side's time for steps (ctx) ended, and fallback otherwise.
func (d *driver) failed(ctx context.Context, err error, fallback, observed string) outcome {
	switch {
	case broken(err):
		d.lost = true
		return outcome{failure: FailureUnavailable}
	case ctx.Err() != nil:
		return outcome{failure: FailureTimeout, exhausted: true}
	}
	return outcome{failure: fallback, observed: observed}
}

// run runs one step.
func (d *driver) run(ctx context.Context, p page, s planned) outcome {
	if s.load {
		return d.settle(ctx, p)
	}
	step := s.step
	switch step.Action {
	case contract.Goto:
		if step.Route != nil {
			return d.goTo(ctx, p, *step.Route)
		}
	case contract.Click:
		if step.Target != nil {
			return d.click(ctx, p, *step.Target, s.drain)
		}
	case contract.Fill:
		if step.Target != nil && step.Value != nil {
			return d.fill(ctx, p, *step.Target, *step.Value)
		}
	case contract.Press:
		if step.Key != nil {
			return d.press(ctx, p, string(*step.Key))
		}
	case contract.WaitFor:
		if step.Target != nil && step.State != nil {
			return d.waitFor(ctx, p, *step.Target, *step.State)
		}
	case contract.Expect:
		if step.Assert != nil {
			return d.expect(ctx, p, *step.Assert)
		}
	case contract.Screenshot:
		return d.screenshot(ctx, p)
	}
	// A step the contract does not allow never reaches a side; one that does is refused as unavailable.
	return outcome{failure: FailureUnavailable}
}

// poll calls try until it reports done or limit passes, every poll interval; try runs with the step's
// context. It returns nil once try reported done, and otherwise the last error try returned, or the step's
// context error when try returned none.
func (d *driver) poll(ctx context.Context, limit time.Duration, try func(context.Context) (bool, error)) error {
	stepCtx, cancel := context.WithTimeout(ctx, limit)
	defer cancel()
	for {
		done, err := try(stepCtx)
		if done {
			return nil
		}
		if broken(err) {
			return err
		}
		timer := time.NewTimer(d.timing.poll)
		select {
		case <-stepCtx.Done():
			timer.Stop()
			if err == nil {
				err = stepCtx.Err()
			}
			return err
		case <-timer.C:
		}
	}
}

// goTo loads route of the application and waits for the page's load.
func (d *driver) goTo(ctx context.Context, p page, route string) outcome {
	loadCtx, cancel := context.WithTimeout(ctx, d.timing.load)
	defer cancel()
	// The route is a path: appended to the application's own origin, it never names another host.
	navigation, err := d.conn.Navigate(loadCtx, p.session, d.base+route)
	if err != nil {
		return d.failed(ctx, err, FailureNavigation, "")
	}
	if navigation.ErrorText != "" {
		// The browser's own text stays out of the report.
		return outcome{failure: FailureNavigation}
	}
	if navigation.LoaderID == "" {
		// A navigation within the document loads nothing.
		return outcome{}
	}
	if err := d.conn.WaitLifecycle(loadCtx, p.session, "load", navigation.LoaderID); err != nil {
		return d.failed(ctx, err, FailureTimeout, "")
	}
	return outcome{}
}

// settle waits for the load a click started.
func (d *driver) settle(ctx context.Context, p page) outcome {
	loadCtx, cancel := context.WithTimeout(ctx, d.timing.load)
	defer cancel()
	if err := d.conn.WaitLifecycle(loadCtx, p.session, "load", ""); err != nil {
		return d.failed(ctx, err, FailureTimeout, "")
	}
	return outcome{}
}

// located is a node with the box it takes on the page.
type located struct {
	node cdp.Node
	quad cdp.Quad
}

// nodes are the DOM nodes target names on the page now.
func (d *driver) nodes(ctx context.Context, p page, target contract.UITarget) ([]cdp.Node, error) {
	root, err := d.conn.Document(ctx, p.session)
	if err != nil {
		return nil, err
	}
	switch target.By {
	case contract.Role:
		return d.conn.QueryAX(ctx, p.session, root, value(target.Role), value(target.Name))
	case contract.Name:
		return d.conn.QueryAX(ctx, p.session, root, "", value(target.Name))
	case contract.TestID:
		return d.conn.QuerySelectorAll(ctx, p.session, root, testIDSelector(value(target.TestID)))
	}
	return nil, nil
}

// locate is the nodes target names that take a box on the page, at most two: enough to tell one from many.
func (d *driver) locate(ctx context.Context, p page, target contract.UITarget) ([]located, error) {
	nodes, err := d.nodes(ctx, p, target)
	if err != nil {
		return nil, err
	}
	var found []located
	for _, node := range nodes[:min(len(nodes), locateMax)] {
		quads, err := d.conn.ContentQuads(ctx, p.session, node)
		if err != nil {
			if broken(err) || ctx.Err() != nil {
				return nil, err
			}
			// A node without a layout takes no box.
			continue
		}
		if quad, ok := box(quads); ok {
			found = append(found, located{node, quad})
			if len(found) == 2 {
				break
			}
		}
	}
	return found, nil
}

// one waits up to the find time for target to name exactly one node with a box.
func (d *driver) one(ctx context.Context, p page, target contract.UITarget) (located, *outcome) {
	var found []located
	count := 0
	err := d.poll(ctx, d.timing.find, func(stepCtx context.Context) (bool, error) {
		var err error
		if found, err = d.locate(stepCtx, p, target); err != nil {
			return false, err
		}
		count = len(found)
		return count == 1, nil
	})
	if err == nil {
		return found[0], nil
	}
	o := d.failed(ctx, err, missing(count), "")
	return located{}, &o
}

// missing is the failure of a step whose target named count nodes instead of one.
func missing(count int) string {
	if count > 1 {
		return FailureAmbiguous
	}
	return FailureNotFound
}

// click clicks the middle of target's box, once it is scrolled into view.
func (d *driver) click(ctx context.Context, p page, target contract.UITarget, drain bool) outcome {
	found, o := d.one(ctx, p, target)
	if o != nil {
		return *o
	}
	stepCtx, cancel := context.WithTimeout(ctx, d.timing.find)
	defer cancel()
	if err := d.conn.ScrollIntoView(stepCtx, p.session, found.node); err != nil {
		return d.failed(ctx, err, FailureNotFound, "")
	}
	quads, err := d.conn.ContentQuads(stepCtx, p.session, found.node)
	if err != nil {
		return d.failed(ctx, err, FailureNotFound, "")
	}
	quad, ok := box(quads)
	if !ok {
		return outcome{failure: FailureNotFound}
	}
	if drain {
		d.conn.Drain(p.session, "Page.lifecycleEvent")
	}
	x, y := quad.Center()
	if err := d.conn.Click(stepCtx, p.session, x, y); err != nil {
		return d.failed(ctx, err, FailureUnavailable, "")
	}
	return outcome{}
}

// fill replaces target's content with the value: typed text, or an account's field put in only now.
func (d *driver) fill(ctx context.Context, p page, target contract.UITarget, v contract.UIValue) outcome {
	text, ok := d.text(v)
	if !ok {
		return outcome{failure: FailureUnavailable}
	}
	found, o := d.one(ctx, p, target)
	if o != nil {
		return *o
	}
	stepCtx, cancel := context.WithTimeout(ctx, d.timing.find)
	defer cancel()
	backspace, _ := cdp.KeyNamed("Backspace")
	for _, act := range []func() error{
		func() error { return d.conn.Focus(stepCtx, p.session, found.node) },
		func() error { return d.conn.Key(stepCtx, p.session, cdp.SelectAll, cdp.ModifierCtrl) },
		func() error { return d.conn.Key(stepCtx, p.session, backspace, 0) },
		func() error { return d.conn.InsertText(stepCtx, p.session, text) },
	} {
		if err := act(); err != nil {
			return d.failed(ctx, err, FailureUnavailable, "")
		}
	}
	return outcome{}
}

// text is what a fill step types.
func (d *driver) text(v contract.UIValue) (string, bool) {
	switch v.From {
	case contract.FromText:
		return value(v.Text), v.Text != nil
	case contract.Account:
		account, ok := d.accounts[value(v.Account)]
		if !ok || v.Field == nil {
			return "", false
		}
		switch *v.Field {
		case contract.Username:
			return account.Username, true
		case contract.Password:
			return account.Password, true
		}
	}
	return "", false
}

// press presses one of the allowed keys on the focused element.
func (d *driver) press(ctx context.Context, p page, name string) outcome {
	key, ok := cdp.KeyNamed(name)
	if !ok {
		return outcome{failure: FailureUnavailable}
	}
	stepCtx, cancel := context.WithTimeout(ctx, d.timing.find)
	defer cancel()
	if err := d.conn.Key(stepCtx, p.session, key, 0); err != nil {
		return d.failed(ctx, err, FailureUnavailable, "")
	}
	return outcome{}
}

// waitFor waits up to the waitFor time for target to show (one node with a box) or to be hidden (none).
func (d *driver) waitFor(ctx context.Context, p page, target contract.UITarget, state contract.UIStepState) outcome {
	count := 0
	err := d.poll(ctx, d.timing.waitFor, func(stepCtx context.Context) (bool, error) {
		found, err := d.locate(stepCtx, p, target)
		if err != nil {
			return false, err
		}
		count = len(found)
		if state == contract.UIStepStateHidden {
			return count == 0, nil
		}
		return count == 1, nil
	})
	if err == nil {
		return outcome{}
	}
	fallback := FailureTimeout
	if state != contract.UIStepStateHidden && count > 1 {
		fallback = FailureAmbiguous
	}
	return d.failed(ctx, err, fallback, "")
}

// expect waits up to the find time for the assertion to hold.
func (d *driver) expect(ctx context.Context, p page, assert contract.UIAssert) outcome {
	switch assert.Kind {
	case contract.UIAssertKindVisible:
		if assert.Target != nil {
			if _, o := d.one(ctx, p, *assert.Target); o != nil {
				return *o
			}
			return outcome{}
		}
	case contract.UIAssertKindHidden:
		if assert.Target != nil {
			err := d.poll(ctx, d.timing.find, func(stepCtx context.Context) (bool, error) {
				found, err := d.locate(stepCtx, p, *assert.Target)
				return err == nil && len(found) == 0, err
			})
			if err != nil {
				return d.failed(ctx, err, FailureMismatch, "The element is visible.")
			}
			return outcome{}
		}
	case contract.UIAssertKindText:
		if assert.Text != nil {
			want, shown := *assert.Text, ""
			err := d.poll(ctx, d.timing.find, func(stepCtx context.Context) (bool, error) {
				names, err := d.conn.FullAXNames(stepCtx, p.session)
				if err != nil {
					return false, err
				}
				shown = strings.Join(names, "\n")
				return strings.Contains(shown, want), nil
			})
			if err != nil {
				return d.failed(ctx, err, FailureMismatch, d.untrusted(shown))
			}
			return outcome{}
		}
	case contract.Path:
		if assert.Route != nil {
			want, shown := *assert.Route, ""
			err := d.poll(ctx, d.timing.find, func(stepCtx context.Context) (bool, error) {
				url, err := d.conn.URL(stepCtx, p.target)
				if err != nil {
					return false, err
				}
				shown = d.pathOf(url)
				return samePath(want, shown), nil
			})
			if err != nil {
				return d.failed(ctx, err, FailureMismatch, d.untrusted(shown))
			}
			return outcome{}
		}
	}
	return outcome{failure: FailureUnavailable}
}

// screenshot captures the page; a capture that fails or is over the size limit leaves the step passed.
func (d *driver) screenshot(ctx context.Context, p page) outcome {
	shot, err := d.shoot(ctx, p)
	if err != nil {
		return d.failed(ctx, err, FailureUnavailable, "")
	}
	return outcome{shot: shot}
}

// capture is the capture a failed step keeps of the page, or nil when the browser cannot take one.
func (d *driver) capture(ctx context.Context, p page) *ShotRef {
	shot, err := d.shoot(ctx, p)
	if err != nil {
		if broken(err) {
			d.lost = true
		}
		return nil
	}
	return shot
}

// shoot captures the page as a PNG of at most contract.PreviewMaxBytes, kept in the side's shots by its
// digest. The error is the end of the connection or of the side's time; any other failure is a failed capture.
func (d *driver) shoot(ctx context.Context, p page) (*ShotRef, error) {
	stepCtx, cancel := context.WithTimeout(ctx, d.timing.find)
	defer cancel()
	var path *string
	if url, err := d.conn.URL(stepCtx, p.target); err == nil {
		path = pointer(d.untrusted(d.pathOf(url)))
	}
	data, err := d.conn.Screenshot(stepCtx, p.session)
	switch {
	case err != nil && (broken(err) || ctx.Err() != nil):
		return nil, err
	case err != nil || !bytes.HasPrefix(data, pngSignature):
		return &ShotRef{Status: ShotFailed, Path: path}, nil
	case len(data) > contract.PreviewMaxBytes:
		return &ShotRef{Status: ShotOmitted, Path: path}, nil
	}
	sum := sha256.Sum256(data)
	digest := hex.EncodeToString(sum[:])
	d.shots[digest] = data
	return &ShotRef{Status: ShotCaptured, Digest: pointer(digest), Path: path}, nil
}

// pathOf is the address url names within the application (its path, query and fragment), or url itself when
// it is elsewhere.
func (d *driver) pathOf(url string) string {
	rest, ok := strings.CutPrefix(url, d.base)
	switch {
	case !ok:
		return url
	case rest == "":
		return "/"
	case rest[0] == '/':
		return rest
	case rest[0] == '?' || rest[0] == '#':
		return "/" + rest
	}
	return url
}

// samePath reports whether the page's address shown is route: the same path, and the same query or fragment
// when route names one.
func samePath(route, shown string) bool {
	wantPath, wantQuery, wantFragment := splitAddress(route)
	path, query, fragment := splitAddress(shown)
	return path == wantPath && (wantQuery == "" || query == wantQuery) && (wantFragment == "" || fragment == wantFragment)
}

func splitAddress(address string) (path, query, fragment string) {
	if i := strings.IndexByte(address, '#'); i >= 0 {
		address, fragment = address[:i], address[i:]
	}
	if i := strings.IndexByte(address, '?'); i >= 0 {
		address, query = address[:i], address[i:]
	}
	return address, query, fragment
}

// untrusted bounds a text of the page before the side replaces its account values (see untrustedEnd).
func (d *driver) untrusted(text string) string { return untrustedEnd(text, d.values) }

// untrustedEnd keeps at most untrustedMax bytes of text from its start. A text cut here loses the start of an
// account value at its end too, so no part of a value is left that the replacement cannot find.
func untrustedEnd(text string, accounts []domain.UIAccountValue) string {
	if len(text) <= untrustedMax {
		return text
	}
	cut := untrustedMax
	for cut > 0 && !utf8.RuneStart(text[cut]) {
		cut--
	}
	text = text[:cut]
	drop := 0
	for _, v := range fixtureValues(accounts) {
		for k := min(len(v)-1, len(text)); k > drop; k-- {
			if strings.HasSuffix(text, v[:k]) {
				drop = k
				break
			}
		}
	}
	return text[:len(text)-drop]
}

// untrustedStart is text whose start was cut off, starting on a character and without the end of an account
// value it may start with, which the replacement could not find either.
func untrustedStart(text string, accounts []domain.UIAccountValue) string {
	start := 0
	for start < len(text) && !utf8.RuneStart(text[start]) {
		start++
	}
	text = text[start:]
	drop := 0
	for _, v := range fixtureValues(accounts) {
		for k := min(len(v)-1, len(text)); k > drop; k-- {
			if strings.HasPrefix(text, v[len(v)-k:]) {
				drop = k
				break
			}
		}
	}
	return text[drop:]
}

// fixtureValues are the texts of the accounts' values a report or a log replaces, each value in each of its
// forms (domain.AccountValueForms).
func fixtureValues(accounts []domain.UIAccountValue) []string {
	var values []string
	for _, account := range accounts {
		values = append(values, domain.AccountValueForms(account.Username)...)
		values = append(values, domain.AccountValueForms(account.Password)...)
	}
	return values
}

// box is the first of quads that takes any room.
func box(quads []cdp.Quad) (cdp.Quad, bool) {
	for _, q := range quads {
		area := 0.0
		for i := 0; i < 8; i += 2 {
			j := (i + 2) % 8
			area += q[i]*q[j+1] - q[j]*q[i+1]
		}
		if area > 0.5 || area < -0.5 {
			return q, true
		}
	}
	return cdp.Quad{}, false
}

// testIDSelector selects the elements whose data-testid is id; the contract's test ids hold no quote, and the
// selector escapes one anyway.
func testIDSelector(id string) string {
	return `[data-testid="` + strings.NewReplacer(`\`, `\\`, `"`, `\"`).Replace(id) + `"]`
}

func value(text *string) string {
	if text == nil {
		return ""
	}
	return *text
}
