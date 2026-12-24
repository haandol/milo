package cdp_test

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"slices"
	"sync"
	"testing"

	"github.com/haandol/milo/server/internal/runtime/cdp"
)

// scripted is a browser that answers every request with the result its method has in replies ({} when it has
// none), after writing the events of events[method] first, and records the requests in order.
type scripted struct {
	*browser
	mu   sync.Mutex
	seen []sent
}

func script(t *testing.T, replies map[string]string, events map[string][]string) *scripted {
	t.Helper()
	s := &scripted{browser: open(t, 0)}
	go func() {
		for {
			raw, err := s.requests.ReadBytes(0)
			if err != nil {
				return
			}
			var req sent
			if json.Unmarshal(bytes.TrimSuffix(raw, []byte{0}), &req) != nil {
				return
			}
			s.mu.Lock()
			s.seen = append(s.seen, req)
			s.mu.Unlock()
			for _, e := range events[req.Method] {
				if s.send(e+"\x00") != nil {
					return
				}
			}
			result, ok := replies[req.Method]
			if !ok {
				result = `{}`
			}
			if s.send(fmt.Sprintf(`{"id":%d,"result":%s,"sessionId":%q}`, req.ID, result, req.SessionID)+"\x00") != nil {
				return
			}
		}
	}()
	return s
}

func (s *scripted) requested() []sent {
	s.mu.Lock()
	defer s.mu.Unlock()
	return slices.Clone(s.seen)
}

func params(t *testing.T, req sent) map[string]any {
	t.Helper()
	var p map[string]any
	if len(req.Params) > 0 {
		if err := json.Unmarshal(req.Params, &p); err != nil {
			t.Fatalf("params of %s are not an object: %s", req.Method, req.Params)
		}
	}
	return p
}

func methods(reqs []sent) []string {
	var out []string
	for _, r := range reqs {
		out = append(out, r.Method)
	}
	return out
}

func TestOpensAFlattenedPageInABrowserContextOfItsOwn(t *testing.T) {
	t.Parallel()
	s := script(t, map[string]string{
		"Browser.getVersion":          `{"product":"HeadlessChrome/140.0","protocolVersion":"1.3"}`,
		"Target.createBrowserContext": `{"browserContextId":"C1"}`,
		"Target.createTarget":         `{"targetId":"T1"}`,
		"Target.attachToTarget":       `{"sessionId":"S1"}`,
		"Target.getTargetInfo":        `{"targetInfo":{"targetId":"T1","url":"http://127.0.0.1:3000/dashboard"}}`,
	}, nil)
	ctx := context.Background()

	v, err := s.conn.GetVersion(ctx)
	if err != nil || v.Product != "HeadlessChrome/140.0" {
		t.Fatalf("version = %+v, %v", v, err)
	}
	browserContext, err := s.conn.CreateBrowserContext(ctx)
	if err != nil || browserContext != "C1" {
		t.Fatalf("browser context = %q, %v", browserContext, err)
	}
	target, err := s.conn.CreateTarget(ctx, browserContext, "about:blank")
	if err != nil || target != "T1" {
		t.Fatalf("target = %q, %v", target, err)
	}
	session, err := s.conn.Attach(ctx, target)
	if err != nil || session != "S1" {
		t.Fatalf("session = %q, %v", session, err)
	}
	url, err := s.conn.URL(ctx, target)
	if err != nil || url != "http://127.0.0.1:3000/dashboard" {
		t.Fatalf("url = %q, %v", url, err)
	}
	if err := s.conn.DisposeBrowserContext(ctx, browserContext); err != nil {
		t.Fatal(err)
	}

	reqs := s.requested()
	want := []string{"Browser.getVersion", "Target.createBrowserContext", "Target.createTarget", "Target.attachToTarget", "Target.getTargetInfo", "Target.disposeBrowserContext"}
	if !slices.Equal(methods(reqs), want) {
		t.Fatalf("methods = %v, want %v", methods(reqs), want)
	}
	for _, r := range reqs {
		if r.SessionID != "" {
			t.Fatalf("%s went to session %q, want the browser", r.Method, r.SessionID)
		}
	}
	if p := params(t, reqs[2]); p["browserContextId"] != "C1" || p["url"] != "about:blank" {
		t.Fatalf("createTarget params = %v", p)
	}
	if p := params(t, reqs[3]); p["targetId"] != "T1" || p["flatten"] != true {
		t.Fatalf("attachToTarget params = %v", p)
	}
	if p := params(t, reqs[4]); p["targetId"] != "T1" {
		t.Fatalf("getTargetInfo params = %v", p)
	}
	if p := params(t, reqs[5]); p["browserContextId"] != "C1" {
		t.Fatalf("disposeBrowserContext params = %v", p)
	}
}

func TestAnIDTheBrowserLeftOutIsMalformed(t *testing.T) {
	t.Parallel()
	s := script(t, map[string]string{"Target.createBrowserContext": `{}`, "Target.createTarget": `{}`, "Target.attachToTarget": `{}`, "DOM.getDocument": `{"root":{}}`}, nil)
	ctx := context.Background()
	if _, err := s.conn.CreateBrowserContext(ctx); !errors.Is(err, cdp.ErrMalformed) {
		t.Fatalf("browser context without id = %v", err)
	}
	if _, err := s.conn.CreateTarget(ctx, "C", "about:blank"); !errors.Is(err, cdp.ErrMalformed) {
		t.Fatalf("target without id = %v", err)
	}
	if _, err := s.conn.Attach(ctx, "T"); !errors.Is(err, cdp.ErrMalformed) {
		t.Fatalf("attach without session = %v", err)
	}
	if _, err := s.conn.Document(ctx, "S"); !errors.Is(err, cdp.ErrMalformed) {
		t.Fatalf("document without root = %v", err)
	}
}

func TestPreparesAPageWithItsDomainsAndFixedEmulation(t *testing.T) {
	t.Parallel()
	s := script(t, nil, nil)
	ctx := context.Background()
	if err := s.conn.EnablePage(ctx, "S"); err != nil {
		t.Fatal(err)
	}
	e := cdp.Emulation{Width: 1280, Height: 800, DeviceScaleFactor: 1, ReducedMotion: true, Timezone: "UTC", Locale: "en-US"}
	if err := s.conn.Emulate(ctx, "S", e); err != nil {
		t.Fatal(err)
	}
	reqs := s.requested()
	got := map[string]map[string]any{}
	for _, r := range reqs {
		if r.SessionID != "S" {
			t.Fatalf("%s went to session %q", r.Method, r.SessionID)
		}
		got[r.Method] = params(t, r)
	}
	for _, m := range []string{"Page.enable", "DOM.enable", "Accessibility.enable"} {
		if _, ok := got[m]; !ok {
			t.Fatalf("%s was not sent: %v", m, methods(reqs))
		}
	}
	if got["Page.setLifecycleEventsEnabled"]["enabled"] != true {
		t.Fatalf("lifecycle events = %v", got["Page.setLifecycleEventsEnabled"])
	}
	if m := got["Emulation.setDeviceMetricsOverride"]; m["width"] != 1280.0 || m["height"] != 800.0 || m["deviceScaleFactor"] != 1.0 || m["mobile"] != false {
		t.Fatalf("device metrics = %v", m)
	}
	media, _ := json.Marshal(got["Emulation.setEmulatedMedia"]["features"])
	if string(media) != `[{"name":"prefers-reduced-motion","value":"reduce"}]` {
		t.Fatalf("emulated media = %s", media)
	}
	if got["Emulation.setTimezoneOverride"]["timezoneId"] != "UTC" || got["Emulation.setLocaleOverride"]["locale"] != "en-US" {
		t.Fatalf("time zone and locale = %v, %v", got["Emulation.setTimezoneOverride"], got["Emulation.setLocaleOverride"])
	}
}

func TestANavigationWaitsForTheLoadOfItsOwnLoader(t *testing.T) {
	t.Parallel()
	s := script(t, map[string]string{
		"Page.navigate": `{"frameId":"F","loaderId":"L2"}`,
	}, map[string][]string{
		// The load of an earlier page and of this navigation both come before the navigation's reply.
		"Page.navigate": {
			`{"method":"Page.lifecycleEvent","params":{"name":"load","loaderId":"L1"},"sessionId":"S"}`,
			`{"method":"Page.lifecycleEvent","params":{"name":"DOMContentLoaded","loaderId":"L2"},"sessionId":"S"}`,
			`{"method":"Page.lifecycleEvent","params":{"name":"load","loaderId":"L2"},"sessionId":"S"}`,
		},
	})
	ctx := context.Background()
	nav, err := s.conn.Navigate(ctx, "S", "http://127.0.0.1:3000/login")
	if err != nil || nav.LoaderID != "L2" || nav.ErrorText != "" {
		t.Fatalf("navigation = %+v, %v", nav, err)
	}
	if p := params(t, s.requested()[0]); p["url"] != "http://127.0.0.1:3000/login" {
		t.Fatalf("navigate params = %v", p)
	}
	if err := s.conn.WaitLifecycle(ctx, "S", "load", nav.LoaderID); err != nil {
		t.Fatalf("load of the navigation = %v", err)
	}
	cancelled, cancel := context.WithCancel(ctx)
	cancel()
	if err := s.conn.WaitLifecycle(cancelled, "S", "load", nav.LoaderID); err == nil {
		t.Fatal("one load answered two waits")
	}
	if err := s.conn.WaitLifecycle(cancelled, "S", "load", ""); err != nil {
		t.Fatalf("load of any loader = %v", err)
	}
}

func TestFindsDistinctNodesTheTreesDoNotIgnore(t *testing.T) {
	t.Parallel()
	s := script(t, map[string]string{
		"DOM.getDocument": `{"root":{"nodeId":1,"backendNodeId":10}}`,
		"Accessibility.queryAXTree": `{"nodes":[
			{"nodeId":"a","backendDOMNodeId":21},
			{"nodeId":"b","backendDOMNodeId":21},
			{"nodeId":"c","ignored":true,"backendDOMNodeId":22},
			{"nodeId":"d"},
			{"nodeId":"t","role":{"type":"role","value":"StaticText"},"backendDOMNodeId":24},
			{"nodeId":"i","role":{"type":"role","value":"InlineTextBox"},"backendDOMNodeId":25},
			{"nodeId":"e","role":{"type":"role","value":"button"},"backendDOMNodeId":23}]}`,
		"DOM.querySelectorAll": `{"nodeIds":[5,5,0,6]}`,
		"Accessibility.getFullAXTree": `{"nodes":[
			{"name":{"type":"computedString","value":"Welcome back"}},
			{"ignored":true,"name":{"type":"computedString","value":"hidden"}},
			{"name":{"type":"computedString","value":""}},
			{"name":{"type":"number","value":3}},
			{},
			{"name":{"type":"computedString","value":"Sign out"}}]}`,
	}, nil)
	ctx := context.Background()
	root, err := s.conn.Document(ctx, "S")
	if err != nil || root.ID != 1 {
		t.Fatalf("document = %+v, %v", root, err)
	}
	byRole, err := s.conn.QueryAX(ctx, "S", root, "button", "Sign in")
	if err != nil || !slices.Equal(byRole, []cdp.Node{{Backend: 21}, {Backend: 23}}) {
		t.Fatalf("nodes by role and name = %v, %v", byRole, err)
	}
	byName, err := s.conn.QueryAX(ctx, "S", root, "", "Email")
	if err != nil || len(byName) != 2 {
		t.Fatalf("nodes by name = %v, %v", byName, err)
	}
	byTestID, err := s.conn.QuerySelectorAll(ctx, "S", root, `[data-testid="save"]`)
	if err != nil || !slices.Equal(byTestID, []cdp.Node{{ID: 5}, {ID: 6}}) {
		t.Fatalf("nodes by selector = %v, %v", byTestID, err)
	}
	names, err := s.conn.FullAXNames(ctx, "S")
	if err != nil || !slices.Equal(names, []string{"Welcome back", "Sign out"}) {
		t.Fatalf("names = %v, %v", names, err)
	}

	reqs := s.requested()
	if p := params(t, reqs[1]); p["nodeId"] != 1.0 || p["role"] != "button" || p["accessibleName"] != "Sign in" {
		t.Fatalf("queryAXTree params = %v", p)
	}
	if p := params(t, reqs[2]); p["accessibleName"] != "Email" || p["role"] != nil {
		t.Fatalf("queryAXTree params without a role = %v", p)
	}
	if p := params(t, reqs[3]); p["nodeId"] != 1.0 || p["selector"] != `[data-testid="save"]` {
		t.Fatalf("querySelectorAll params = %v", p)
	}
	if _, err := s.conn.QuerySelectorAll(ctx, "S", cdp.Node{Backend: 10}, "a"); err == nil {
		t.Fatal("a selector query under a node without a node id was sent")
	}
}

func TestClicksTheCenterOfANodesBoxAndTypesIntoIt(t *testing.T) {
	t.Parallel()
	s := script(t, map[string]string{
		"DOM.getContentQuads": `{"quads":[[1,2,3],[10,20,30,20,30,40,10,40]]}`,
	}, nil)
	ctx := context.Background()
	node := cdp.Node{Backend: 21}
	if err := s.conn.ScrollIntoView(ctx, "S", node); err != nil {
		t.Fatal(err)
	}
	quads, err := s.conn.ContentQuads(ctx, "S", node)
	if err != nil || len(quads) != 1 {
		t.Fatalf("quads = %v, %v", quads, err)
	}
	x, y := quads[0].Center()
	if x != 20 || y != 30 {
		t.Fatalf("center = %v, %v", x, y)
	}
	if err := s.conn.Click(ctx, "S", x, y); err != nil {
		t.Fatal(err)
	}
	if err := s.conn.Focus(ctx, "S", cdp.Node{ID: 5}); err != nil {
		t.Fatal(err)
	}
	if err := s.conn.InsertText(ctx, "S", "member@example.test"); err != nil {
		t.Fatal(err)
	}

	reqs := s.requested()
	for _, i := range []int{0, 1} {
		if p := params(t, reqs[i]); p["backendNodeId"] != 21.0 || p["nodeId"] != nil {
			t.Fatalf("%s params = %v", reqs[i].Method, p)
		}
	}
	var mouse []string
	for _, r := range reqs[2:5] {
		p := params(t, r)
		if r.Method != "Input.dispatchMouseEvent" || p["x"] != 20.0 || p["y"] != 30.0 {
			t.Fatalf("mouse event = %s %v", r.Method, p)
		}
		mouse = append(mouse, p["type"].(string))
		if p["type"] != "mouseMoved" && (p["button"] != "left" || p["clickCount"] != 1.0) {
			t.Fatalf("mouse button event = %v", p)
		}
	}
	if !slices.Equal(mouse, []string{"mouseMoved", "mousePressed", "mouseReleased"}) {
		t.Fatalf("mouse events = %v", mouse)
	}
	if p := params(t, reqs[5]); reqs[5].Method != "DOM.focus" || p["nodeId"] != 5.0 || p["backendNodeId"] != nil {
		t.Fatalf("focus = %s %v", reqs[5].Method, p)
	}
	if p := params(t, reqs[6]); reqs[6].Method != "Input.insertText" || p["text"] != "member@example.test" {
		t.Fatalf("insert = %s %v", reqs[6].Method, p)
	}
}

func TestPressesNamedKeysAndSelectsAllWithControl(t *testing.T) {
	t.Parallel()
	s := script(t, nil, nil)
	ctx := context.Background()
	for _, name := range []string{"Enter", "Tab", "Escape", "Backspace", "Space", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"} {
		if _, ok := cdp.KeyNamed(name); !ok {
			t.Fatalf("key %s is not named", name)
		}
	}
	if _, ok := cdp.KeyNamed("F12"); ok {
		t.Fatal("a key no press step names is named")
	}
	enter, _ := cdp.KeyNamed("Enter")
	if err := s.conn.Key(ctx, "S", enter, 0); err != nil {
		t.Fatal(err)
	}
	if err := s.conn.Key(ctx, "S", cdp.SelectAll, cdp.ModifierCtrl); err != nil {
		t.Fatal(err)
	}

	reqs := s.requested()
	if len(reqs) != 4 {
		t.Fatalf("key events = %v", methods(reqs))
	}
	var events []map[string]any
	for _, r := range reqs {
		if r.Method != "Input.dispatchKeyEvent" || r.SessionID != "S" {
			t.Fatalf("key event = %+v", r)
		}
		events = append(events, params(t, r))
	}
	if e := events[0]; e["type"] != "keyDown" || e["key"] != "Enter" || e["text"] != "\r" || e["windowsVirtualKeyCode"] != 13.0 {
		t.Fatalf("enter down = %v", e)
	}
	if e := events[1]; e["type"] != "keyUp" || e["key"] != "Enter" {
		t.Fatalf("enter up = %v", e)
	}
	if e := events[2]; e["type"] != "rawKeyDown" || e["key"] != "a" || e["modifiers"] != float64(cdp.ModifierCtrl) || e["text"] != nil {
		t.Fatalf("control A down = %v", e)
	}
	if commands, _ := json.Marshal(events[2]["commands"]); string(commands) != `["selectAll"]` {
		t.Fatalf("control A commands = %s", commands)
	}
	if e := events[3]; e["type"] != "keyUp" || e["modifiers"] != float64(cdp.ModifierCtrl) {
		t.Fatalf("control A up = %v", e)
	}
}

func TestCapturesTheViewportAsItsDecodedBytes(t *testing.T) {
	t.Parallel()
	png := []byte("\x89PNG\r\n\x1a\nimage")
	s := script(t, map[string]string{
		"Page.captureScreenshot": fmt.Sprintf(`{"data":%q}`, base64.StdEncoding.EncodeToString(png)),
	}, nil)
	got, err := s.conn.Screenshot(context.Background(), "S")
	if err != nil || !bytes.Equal(got, png) {
		t.Fatalf("screenshot = %q, %v", got, err)
	}
	if p := params(t, s.requested()[0]); p["format"] != "png" {
		t.Fatalf("capture params = %v", p)
	}

	for _, data := range []string{`{"data":"not base64!"}`, `{"data":""}`, `{}`} {
		bad := script(t, map[string]string{"Page.captureScreenshot": data}, nil)
		if _, err := bad.conn.Screenshot(context.Background(), "S"); !errors.Is(err, cdp.ErrMalformed) {
			t.Fatalf("capture %s = %v, want ErrMalformed", data, err)
		}
	}
}

func TestClosingTheBrowserSucceedsWhenItClosesItsPipeFirst(t *testing.T) {
	t.Parallel()
	b := open(t, 0)
	done := make(chan error, 1)
	go func() { done <- b.conn.CloseBrowser(context.Background()) }()
	if req := b.next(t); req.Method != "Browser.close" {
		t.Fatalf("method = %s", req.Method)
	}
	_ = b.out.Close()
	if err := receive(t, done); err != nil {
		t.Fatalf("close browser = %v", err)
	}

	answered := script(t, nil, nil)
	if err := answered.conn.CloseBrowser(context.Background()); err != nil {
		t.Fatalf("close browser with a reply = %v", err)
	}
}
