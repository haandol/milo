// Package browsertest is a stand-in for headless Chromium on its --remote-debugging-pipe, for tests of UI test
// sides: it answers the DevTools commands a side sends with pages an App describes, with browser contexts of
// their own cookies, and records what it was asked. It never runs a real browser or a page script.
package browsertest

import (
	"bufio"
	"bytes"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"slices"
	"strconv"
	"strings"
	"sync"
)

// PNG is the signature of a PNG, the start of every capture the stand-in answers.
var PNG = []byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n'}

// App is the application the browser shows: the page a route shows to a browser context's state.
type App func(route string, state *State) Page

// State is one browser context's: its cookies.
type State struct {
	Cookies map[string]string
}

// Page is what a route shows. Elements are laid out one under the other.
type Page struct {
	// Route is where the page ends up (a redirect); empty means the route asked for.
	Route string
	// Texts are static texts the accessibility tree names.
	Texts    []string
	Elements []Element
}

// Element is one element of a page.
type Element struct {
	Role   string
	Name   string
	TestID string
	// Hidden elements take no box and the accessibility tree ignores them.
	Hidden bool
	// Click runs when the element is clicked, with what was typed into the page's elements by their names; it
	// returns the route the page loads next, or "" to stay.
	Click func(typed map[string]string, state *State) string
}

// Browser answers one side's DevTools commands.
type Browser struct {
	App App
	// Port is the application's loopback port: a navigation elsewhere fails.
	Port int64
	// Product is the browser's name in its version.
	Product string
	// Capture is the PNG a capture of route answers; nil answers a small PNG naming the route.
	Capture func(route string) []byte
	// Noise writes bytes that are not JSON, replies to ids never asked and events of unknown sessions before
	// every reply.
	Noise bool
	// Hang names methods the browser never answers.
	Hang map[string]bool
	// Fail names methods the browser answers with an error reply.
	Fail map[string]bool
	// Crash names methods the browser ends at, without answering: it closes its pipe as a crashed browser.
	Crash map[string]bool

	mu       sync.Mutex
	calls    []string
	contexts map[string]*browserContext
	targets  map[string]*target
	sessions map[string]*target
	next     int
}

type browserContext struct{ state State }

type target struct {
	id      string
	context *browserContext
	session string
	url     string
	route   string
	page    Page
	typed   map[int]string
	focused int
	all     bool
	loads   int
}

type message struct {
	ID        int64           `json:"id"`
	Method    string          `json:"method"`
	Params    json.RawMessage `json:"params"`
	SessionID string          `json:"sessionId"`
}

// Methods are the methods the browser was asked for, in order.
func (b *Browser) Methods() []string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return slices.Clone(b.calls)
}

// Serve answers the commands read from commands on replies until the browser is asked to close or commands
// ends, and then closes both files.
func (b *Browser) Serve(commands, replies *os.File) {
	defer commands.Close()
	defer replies.Close()
	b.serve(commands, replies)
}

func (b *Browser) serve(commands io.Reader, replies io.Writer) {
	b.mu.Lock()
	b.contexts, b.targets, b.sessions = map[string]*browserContext{}, map[string]*target{}, map[string]*target{}
	b.mu.Unlock()
	reader := bufio.NewReader(commands)
	for {
		raw, err := reader.ReadBytes(0)
		if err != nil {
			return
		}
		var m message
		if json.Unmarshal(raw[:len(raw)-1], &m) != nil {
			continue
		}
		b.mu.Lock()
		b.calls = append(b.calls, m.Method)
		b.mu.Unlock()
		if b.Crash[m.Method] {
			return
		}
		if b.Hang[m.Method] {
			continue
		}
		if b.Noise {
			write(replies, []byte("not json"))
			write(replies, []byte(`{"id":987654321,"result":{}}`))
			write(replies, []byte(`{"method":"Page.lifecycleEvent","sessionId":"unknown","params":{"name":"load"}}`))
		}
		if b.Fail[m.Method] {
			reply(replies, m, nil, &struct {
				Code    int    `json:"code"`
				Message string `json:"message"`
			}{-32000, "refused"})
			continue
		}
		result, events, closing := b.answer(m)
		if result == nil {
			reply(replies, m, nil, &struct {
				Code    int    `json:"code"`
				Message string `json:"message"`
			}{-32601, "'" + m.Method + "' wasn't found"})
		} else {
			reply(replies, m, result, nil)
		}
		for _, e := range events {
			write(replies, e)
		}
		if closing {
			return
		}
	}
}

func write(w io.Writer, message []byte) { _, _ = w.Write(append(message, 0)) }

func reply(w io.Writer, m message, result any, failure any) {
	out := map[string]any{"id": m.ID}
	if m.SessionID != "" {
		out["sessionId"] = m.SessionID
	}
	if failure != nil {
		out["error"] = failure
	} else {
		out["result"] = result
	}
	encoded, _ := json.Marshal(out)
	write(w, encoded)
}

// node ids: the document is 1, element i is 100+i, its backend node 1000+i, and the backend node of the text
// it holds 5000+i: the text takes the element's box, as a real page's text does.
const (
	documentNode = 1
	elementNode  = 100
	backendNode  = 1000
	textNode     = 5000
)

func (b *Browser) answer(m message) (result any, events [][]byte, closing bool) {
	b.mu.Lock()
	defer b.mu.Unlock()
	var p map[string]any
	_ = json.Unmarshal(m.Params, &p)
	t := b.sessions[m.SessionID]
	empty := map[string]any{}
	switch m.Method {
	case "Browser.getVersion":
		return map[string]any{"protocolVersion": "1.3", "product": b.Product, "revision": "0", "userAgent": "stand-in", "jsVersion": "0"}, nil, false
	case "Browser.close":
		return empty, nil, true
	case "Target.createBrowserContext":
		b.next++
		id := "context-" + strconv.Itoa(b.next)
		b.contexts[id] = &browserContext{state: State{Cookies: map[string]string{}}}
		return map[string]any{"browserContextId": id}, nil, false
	case "Target.disposeBrowserContext":
		id, _ := p["browserContextId"].(string)
		if _, ok := b.contexts[id]; !ok {
			return nil, nil, false
		}
		delete(b.contexts, id)
		return empty, nil, false
	case "Target.createTarget":
		c := b.contexts[str(p["browserContextId"])]
		if c == nil {
			return nil, nil, false
		}
		b.next++
		id := "target-" + strconv.Itoa(b.next)
		b.targets[id] = &target{id: id, context: c, url: str(p["url"]), typed: map[int]string{}, focused: -1}
		return map[string]any{"targetId": id}, nil, false
	case "Target.attachToTarget":
		target := b.targets[str(p["targetId"])]
		if target == nil {
			return nil, nil, false
		}
		b.next++
		target.session = "session-" + strconv.Itoa(b.next)
		b.sessions[target.session] = target
		return map[string]any{"sessionId": target.session}, nil, false
	case "Target.getTargetInfo":
		target := b.targets[str(p["targetId"])]
		if target == nil {
			return nil, nil, false
		}
		return map[string]any{"targetInfo": map[string]any{"targetId": target.id, "url": target.url}}, nil, false
	}
	if t == nil {
		return nil, nil, false
	}
	switch m.Method {
	case "Page.enable", "Page.setLifecycleEventsEnabled", "DOM.enable", "Accessibility.enable",
		"Emulation.setDeviceMetricsOverride", "Emulation.setEmulatedMedia", "Emulation.setTimezoneOverride",
		"Emulation.setLocaleOverride":
		return empty, nil, false
	case "Page.navigate":
		url := str(p["url"])
		route, ok := strings.CutPrefix(url, b.origin())
		if !ok || !strings.HasPrefix(route, "/") {
			return map[string]any{"frameId": "frame", "loaderId": "", "errorText": "net::ERR_BLOCKED_BY_CLIENT"}, nil, false
		}
		loader, event := b.load(t, route)
		return map[string]any{"frameId": "frame", "loaderId": loader}, [][]byte{event}, false
	case "DOM.getDocument":
		return map[string]any{"root": map[string]any{"nodeId": documentNode, "backendNodeId": documentNode}}, nil, false
	case "Accessibility.queryAXTree":
		name, role := str(p["accessibleName"]), str(p["role"])
		nodes := []any{}
		for i, e := range t.page.Elements {
			if e.Name == name && (role == "" || e.Role == role) {
				nodes = append(nodes, map[string]any{
					"nodeId": "ax-" + strconv.Itoa(i), "ignored": e.Hidden, "backendDOMNodeId": backendNode + i,
					"role": map[string]any{"type": "role", "value": e.Role}, "name": map[string]any{"type": "computedString", "value": e.Name},
				})
				// The element's own text repeats its name.
				nodes = append(nodes, map[string]any{
					"nodeId": "text-" + strconv.Itoa(i), "ignored": e.Hidden, "backendDOMNodeId": textNode + i,
					"role": map[string]any{"type": "role", "value": "StaticText"}, "name": map[string]any{"type": "computedString", "value": e.Name},
				})
			}
		}
		return map[string]any{"nodes": nodes}, nil, false
	case "DOM.querySelectorAll":
		selector := str(p["selector"])
		ids := []int{}
		for i, e := range t.page.Elements {
			if e.TestID != "" && selector == `[data-testid="`+e.TestID+`"]` {
				ids = append(ids, elementNode+i)
			}
		}
		return map[string]any{"nodeIds": ids}, nil, false
	case "DOM.getContentQuads", "DOM.scrollIntoViewIfNeeded", "DOM.focus":
		i, ok := element(t, p)
		if !ok || t.page.Elements[i].Hidden {
			return nil, nil, false
		}
		switch m.Method {
		case "DOM.getContentQuads":
			top := float64(i * 50)
			return map[string]any{"quads": [][]float64{{0, top, 200, top, 200, top + 40, 0, top + 40}}}, nil, false
		case "DOM.focus":
			t.focused, t.all = i, false
		}
		return empty, nil, false
	case "Input.dispatchMouseEvent":
		if str(p["type"]) != "mouseReleased" {
			return empty, nil, false
		}
		y, _ := p["y"].(float64)
		i := int(y) / 50
		if i < 0 || i >= len(t.page.Elements) || t.page.Elements[i].Hidden || t.page.Elements[i].Click == nil {
			return empty, nil, false
		}
		typed := map[string]string{}
		for j, text := range t.typed {
			typed[t.page.Elements[j].Name] = text
		}
		next := t.page.Elements[i].Click(typed, &t.context.state)
		if next == "" {
			return empty, nil, false
		}
		_, event := b.load(t, next)
		return empty, [][]byte{event}, false
	case "Input.dispatchKeyEvent":
		if commands, _ := p["commands"].([]any); slices.Contains(commands, any("selectAll")) {
			t.all = true
		}
		if str(p["key"]) == "Backspace" && str(p["type"]) != "keyUp" && t.all && t.focused >= 0 {
			t.typed[t.focused], t.all = "", false
		}
		return empty, nil, false
	case "Input.insertText":
		if t.focused >= 0 {
			t.typed[t.focused] += str(p["text"])
		}
		return empty, nil, false
	case "Accessibility.getFullAXTree":
		nodes := []any{}
		for _, text := range t.page.Texts {
			nodes = append(nodes, map[string]any{"role": map[string]any{"value": "StaticText"}, "name": map[string]any{"value": text}})
		}
		for _, e := range t.page.Elements {
			nodes = append(nodes, map[string]any{"ignored": e.Hidden, "role": map[string]any{"value": e.Role}, "name": map[string]any{"value": e.Name}})
		}
		return map[string]any{"nodes": nodes}, nil, false
	case "Page.captureScreenshot":
		data := append(slices.Clone(PNG), []byte(t.route)...)
		if b.Capture != nil {
			data = b.Capture(t.route)
		}
		return map[string]any{"data": base64.StdEncoding.EncodeToString(data)}, nil, false
	}
	return nil, nil, false
}

func (b *Browser) origin() string { return "http://127.0.0.1:" + strconv.FormatInt(b.Port, 10) }

// load shows route in the target's page and returns its loader and its load event.
func (b *Browser) load(t *target, route string) (string, []byte) {
	page := Page{}
	if b.App != nil {
		page = b.App(route, &t.context.state)
	}
	if page.Route != "" {
		route = page.Route
	}
	t.route, t.url, t.page, t.typed, t.focused, t.all = route, b.origin()+route, page, map[int]string{}, -1, false
	t.loads++
	loader := fmt.Sprintf("loader-%s-%d", t.id, t.loads)
	event, _ := json.Marshal(map[string]any{
		"method": "Page.lifecycleEvent", "sessionId": t.session,
		"params": map[string]any{"frameId": "frame", "loaderId": loader, "name": "load", "timestamp": 1},
	})
	return loader, event
}

// element is the page's element a node parameter names.
func element(t *target, p map[string]any) (int, bool) {
	var i int
	if id, ok := p["nodeId"].(float64); ok && id != 0 {
		i = int(id) - elementNode
	} else if id, ok := p["backendNodeId"].(float64); ok && id >= textNode {
		i = int(id) - textNode
	} else if id, ok := p["backendNodeId"].(float64); ok {
		i = int(id) - backendNode
	} else {
		return 0, false
	}
	return i, i >= 0 && i < len(t.page.Elements)
}

func str(v any) string {
	s, _ := v.(string)
	return s
}

// Shown reports whether data is a capture the stand-in made of route.
func Shown(data []byte, route string) bool {
	return bytes.Equal(data, append(slices.Clone(PNG), []byte(route)...))
}
