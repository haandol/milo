package cdp

import (
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
)

// The typed commands a UI test side drives the browser with. None of them evaluates script in the page.

// Version is what the browser reports about itself.
type Version struct {
	ProtocolVersion string `json:"protocolVersion"`
	Product         string `json:"product"`
	Revision        string `json:"revision"`
	UserAgent       string `json:"userAgent"`
	JSVersion       string `json:"jsVersion"`
}

// GetVersion asks the browser for its version; its first answer proves the browser is up.
func (c *Conn) GetVersion(ctx context.Context) (Version, error) {
	var v Version
	err := c.Call(ctx, "", "Browser.getVersion", nil, &v)
	return v, err
}

// CloseBrowser asks the browser to close. The browser may close its pipe before it answers, which counts as
// closed.
func (c *Conn) CloseBrowser(ctx context.Context) error {
	err := c.Call(ctx, "", "Browser.close", nil, nil)
	if errors.Is(err, ErrClosed) {
		return nil
	}
	return err
}

// CreateBrowserContext creates a browser context with cookies and storage of its own.
func (c *Conn) CreateBrowserContext(ctx context.Context) (string, error) {
	var out struct {
		BrowserContextID string `json:"browserContextId"`
	}
	if err := c.Call(ctx, "", "Target.createBrowserContext", struct{}{}, &out); err != nil {
		return "", err
	}
	if out.BrowserContextID == "" {
		return "", fmt.Errorf("%w: Target.createBrowserContext", ErrMalformed)
	}
	return out.BrowserContextID, nil
}

// DisposeBrowserContext closes a browser context and every page in it.
func (c *Conn) DisposeBrowserContext(ctx context.Context, browserContext string) error {
	return c.Call(ctx, "", "Target.disposeBrowserContext", map[string]string{"browserContextId": browserContext}, nil)
}

// CreateTarget opens a page at url in a browser context and returns its target id.
func (c *Conn) CreateTarget(ctx context.Context, browserContext, url string) (string, error) {
	var out struct {
		TargetID string `json:"targetId"`
	}
	params := map[string]string{"url": url, "browserContextId": browserContext}
	if err := c.Call(ctx, "", "Target.createTarget", params, &out); err != nil {
		return "", err
	}
	if out.TargetID == "" {
		return "", fmt.Errorf("%w: Target.createTarget", ErrMalformed)
	}
	return out.TargetID, nil
}

// Attach attaches to a target as a flattened session and returns the session id, which is tracked from the
// reply on.
func (c *Conn) Attach(ctx context.Context, target string) (string, error) {
	var out struct {
		SessionID string `json:"sessionId"`
	}
	params := map[string]any{"targetId": target, "flatten": true}
	if err := c.Call(ctx, "", "Target.attachToTarget", params, &out); err != nil {
		return "", err
	}
	if out.SessionID == "" {
		return "", fmt.Errorf("%w: Target.attachToTarget", ErrMalformed)
	}
	return out.SessionID, nil
}

// URL is the address the target shows now.
func (c *Conn) URL(ctx context.Context, target string) (string, error) {
	var out struct {
		TargetInfo struct {
			URL string `json:"url"`
		} `json:"targetInfo"`
	}
	if err := c.Call(ctx, "", "Target.getTargetInfo", map[string]string{"targetId": target}, &out); err != nil {
		return "", err
	}
	return out.TargetInfo.URL, nil
}

// EnablePage turns on the page, lifecycle, DOM and accessibility domains a session's commands and events need.
func (c *Conn) EnablePage(ctx context.Context, session string) error {
	steps := []struct {
		method string
		params any
	}{
		{"Page.enable", nil},
		{"Page.setLifecycleEventsEnabled", map[string]bool{"enabled": true}},
		{"DOM.enable", nil},
		{"Accessibility.enable", nil},
	}
	for _, step := range steps {
		if err := c.Call(ctx, session, step.method, step.params, nil); err != nil {
			return err
		}
	}
	return nil
}

// Emulation is the fixed screen and environment a page renders with.
type Emulation struct {
	Width, Height     int
	DeviceScaleFactor float64
	ReducedMotion     bool
	Timezone, Locale  string
}

// Emulate fixes the page's screen size, reduced motion, time zone and locale.
func (c *Conn) Emulate(ctx context.Context, session string, e Emulation) error {
	motion := "no-preference"
	if e.ReducedMotion {
		motion = "reduce"
	}
	steps := []struct {
		method string
		params any
	}{
		{"Emulation.setDeviceMetricsOverride", map[string]any{
			"width": e.Width, "height": e.Height, "deviceScaleFactor": e.DeviceScaleFactor, "mobile": false,
		}},
		{"Emulation.setEmulatedMedia", map[string]any{
			"features": []map[string]string{{"name": "prefers-reduced-motion", "value": motion}},
		}},
		{"Emulation.setTimezoneOverride", map[string]string{"timezoneId": e.Timezone}},
		{"Emulation.setLocaleOverride", map[string]string{"locale": e.Locale}},
	}
	for _, step := range steps {
		if err := c.Call(ctx, session, step.method, step.params, nil); err != nil {
			return err
		}
	}
	return nil
}

// Navigation is what the browser answers to a navigation. ErrorText is the browser's text for a navigation
// that failed; keep it out of logs.
type Navigation struct {
	FrameID   string `json:"frameId"`
	LoaderID  string `json:"loaderId"`
	ErrorText string `json:"errorText"`
}

// Navigate loads url in the session's page.
func (c *Conn) Navigate(ctx context.Context, session, url string) (Navigation, error) {
	var n Navigation
	err := c.Call(ctx, session, "Page.navigate", map[string]string{"url": url}, &n)
	return n, err
}

// WaitLifecycle waits for the lifecycle event name ("load" and the like) of the loader, or of any loader when
// loader is empty.
func (c *Conn) WaitLifecycle(ctx context.Context, session, name, loader string) error {
	_, err := c.Wait(ctx, session, "Page.lifecycleEvent", func(params json.RawMessage) bool {
		var e struct {
			Name     string `json:"name"`
			LoaderID string `json:"loaderId"`
		}
		return json.Unmarshal(params, &e) == nil && e.Name == name && (loader == "" || e.LoaderID == loader)
	})
	return err
}

// Node names a DOM node by its node id, or by its backend node id when ID is zero.
type Node struct {
	ID      int64
	Backend int64
}

type nodeParams struct {
	NodeID        int64 `json:"nodeId,omitempty"`
	BackendNodeID int64 `json:"backendNodeId,omitempty"`
}

func (n Node) params() nodeParams {
	if n.ID != 0 {
		return nodeParams{NodeID: n.ID}
	}
	return nodeParams{BackendNodeID: n.Backend}
}

// Document returns the root node of the session's page.
func (c *Conn) Document(ctx context.Context, session string) (Node, error) {
	var out struct {
		Root struct {
			NodeID        int64 `json:"nodeId"`
			BackendNodeID int64 `json:"backendNodeId"`
		} `json:"root"`
	}
	if err := c.Call(ctx, session, "DOM.getDocument", map[string]int{"depth": 0}, &out); err != nil {
		return Node{}, err
	}
	if out.Root.NodeID == 0 && out.Root.BackendNodeID == 0 {
		return Node{}, fmt.Errorf("%w: DOM.getDocument", ErrMalformed)
	}
	return Node{ID: out.Root.NodeID, Backend: out.Root.BackendNodeID}, nil
}

// QueryAX returns the distinct DOM nodes under root whose accessible name is name and, unless role is empty,
// whose role is role. Nodes the accessibility tree ignores, nodes with no DOM node, and text (the StaticText and
// InlineTextBox nodes that repeat the name of the element holding them) are left out.
func (c *Conn) QueryAX(ctx context.Context, session string, root Node, role, name string) ([]Node, error) {
	params := struct {
		nodeParams
		AccessibleName string `json:"accessibleName"`
		Role           string `json:"role,omitempty"`
	}{root.params(), name, role}
	var out struct {
		Nodes []axNode `json:"nodes"`
	}
	if err := c.Call(ctx, session, "Accessibility.queryAXTree", params, &out); err != nil {
		return nil, err
	}
	var nodes []Node
	seen := map[int64]bool{}
	for _, n := range out.Nodes {
		if n.Ignored || n.BackendDOMNodeID <= 0 || seen[n.BackendDOMNodeID] || n.text() {
			continue
		}
		seen[n.BackendDOMNodeID] = true
		nodes = append(nodes, Node{Backend: n.BackendDOMNodeID})
	}
	return nodes, nil
}

// FullAXNames returns the accessible names in the page's accessibility tree that are text, in tree order,
// leaving out ignored nodes and empty names.
func (c *Conn) FullAXNames(ctx context.Context, session string) ([]string, error) {
	var out struct {
		Nodes []axNode `json:"nodes"`
	}
	if err := c.Call(ctx, session, "Accessibility.getFullAXTree", struct{}{}, &out); err != nil {
		return nil, err
	}
	var names []string
	for _, n := range out.Nodes {
		if n.Ignored || n.Name == nil {
			continue
		}
		var text string
		if json.Unmarshal(n.Name.Value, &text) == nil && text != "" {
			names = append(names, text)
		}
	}
	return names, nil
}

type axNode struct {
	Ignored          bool     `json:"ignored"`
	Role             *axValue `json:"role"`
	Name             *axValue `json:"name"`
	BackendDOMNodeID int64    `json:"backendDOMNodeId"`
}

// text reports whether the node is a text node rather than an element.
func (n axNode) text() bool {
	if n.Role == nil {
		return false
	}
	var role string
	return json.Unmarshal(n.Role.Value, &role) == nil && (role == "StaticText" || role == "InlineTextBox")
}

type axValue struct {
	Value json.RawMessage `json:"value"`
}

// QuerySelectorAll returns the nodes under root that selector matches.
func (c *Conn) QuerySelectorAll(ctx context.Context, session string, root Node, selector string) ([]Node, error) {
	if root.ID == 0 {
		return nil, fmt.Errorf("cdp: DOM.querySelectorAll needs a node id")
	}
	var out struct {
		NodeIDs []int64 `json:"nodeIds"`
	}
	params := map[string]any{"nodeId": root.ID, "selector": selector}
	if err := c.Call(ctx, session, "DOM.querySelectorAll", params, &out); err != nil {
		return nil, err
	}
	var nodes []Node
	seen := map[int64]bool{}
	for _, id := range out.NodeIDs {
		if id <= 0 || seen[id] {
			continue
		}
		seen[id] = true
		nodes = append(nodes, Node{ID: id})
	}
	return nodes, nil
}

// ScrollIntoView scrolls the node into the viewport when it is not already there.
func (c *Conn) ScrollIntoView(ctx context.Context, session string, node Node) error {
	return c.Call(ctx, session, "DOM.scrollIntoViewIfNeeded", node.params(), nil)
}

// Focus focuses the node.
func (c *Conn) Focus(ctx context.Context, session string, node Node) error {
	return c.Call(ctx, session, "DOM.focus", node.params(), nil)
}

// Quad is four corners of a box on the page, x then y for each.
type Quad [8]float64

// Center is the point between the quad's corners.
func (q Quad) Center() (x, y float64) {
	for i := 0; i < 8; i += 2 {
		x += q[i]
		y += q[i+1]
	}
	return x / 4, y / 4
}

// ContentQuads returns the boxes the node's content takes on the page; a box that is not four corners is left
// out.
func (c *Conn) ContentQuads(ctx context.Context, session string, node Node) ([]Quad, error) {
	var out struct {
		Quads [][]float64 `json:"quads"`
	}
	if err := c.Call(ctx, session, "DOM.getContentQuads", node.params(), &out); err != nil {
		return nil, err
	}
	var quads []Quad
	for _, q := range out.Quads {
		if len(q) == len(Quad{}) {
			quads = append(quads, Quad(q))
		}
	}
	return quads, nil
}

// Click moves the mouse to x, y and clicks the left button there.
func (c *Conn) Click(ctx context.Context, session string, x, y float64) error {
	events := []map[string]any{
		{"type": "mouseMoved", "x": x, "y": y},
		{"type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1},
		{"type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": 1},
	}
	for _, e := range events {
		if err := c.Call(ctx, session, "Input.dispatchMouseEvent", e, nil); err != nil {
			return err
		}
	}
	return nil
}

// InsertText types text into the focused element as one input.
func (c *Conn) InsertText(ctx context.Context, session, text string) error {
	return c.Call(ctx, session, "Input.insertText", map[string]string{"text": text}, nil)
}

// KeyDef is the description of a key the browser receives with its key events.
type KeyDef struct {
	Key     string
	Code    string
	KeyCode int
	// Text is what the key types, if anything; a key pressed with a modifier other than Shift types nothing.
	Text string
	// Commands are the editing commands the key runs, for a shortcut the platform does not map by itself.
	Commands []string
}

// The modifier bits of a key event.
const (
	ModifierAlt   = 1
	ModifierCtrl  = 2
	ModifierMeta  = 4
	ModifierShift = 8
)

// KeyNamed returns the key a press step may name by name, and false for any other name.
func KeyNamed(name string) (KeyDef, bool) {
	k, ok := keys[name]
	return k, ok
}

var keys = map[string]KeyDef{
	"Enter":      {Key: "Enter", Code: "Enter", KeyCode: 13, Text: "\r"},
	"Tab":        {Key: "Tab", Code: "Tab", KeyCode: 9},
	"Escape":     {Key: "Escape", Code: "Escape", KeyCode: 27},
	"Backspace":  {Key: "Backspace", Code: "Backspace", KeyCode: 8},
	"Space":      {Key: " ", Code: "Space", KeyCode: 32, Text: " "},
	"ArrowUp":    {Key: "ArrowUp", Code: "ArrowUp", KeyCode: 38},
	"ArrowDown":  {Key: "ArrowDown", Code: "ArrowDown", KeyCode: 40},
	"ArrowLeft":  {Key: "ArrowLeft", Code: "ArrowLeft", KeyCode: 37},
	"ArrowRight": {Key: "ArrowRight", Code: "ArrowRight", KeyCode: 39},
}

// SelectAll is the A key that, pressed with ModifierCtrl, selects the focused field's content.
var SelectAll = KeyDef{Key: "a", Code: "KeyA", KeyCode: 65, Text: "a", Commands: []string{"selectAll"}}

// Key presses and releases k with the modifier bits.
func (c *Conn) Key(ctx context.Context, session string, k KeyDef, modifiers int) error {
	text := k.Text
	if modifiers&^ModifierShift != 0 {
		text = ""
	}
	down := map[string]any{
		"type": "rawKeyDown", "modifiers": modifiers, "key": k.Key, "code": k.Code,
		"windowsVirtualKeyCode": k.KeyCode, "nativeVirtualKeyCode": k.KeyCode,
	}
	if text != "" {
		down["type"] = "keyDown"
		down["text"] = text
		down["unmodifiedText"] = text
	}
	if len(k.Commands) > 0 {
		down["commands"] = k.Commands
	}
	up := map[string]any{
		"type": "keyUp", "modifiers": modifiers, "key": k.Key, "code": k.Code,
		"windowsVirtualKeyCode": k.KeyCode, "nativeVirtualKeyCode": k.KeyCode,
	}
	for _, e := range []map[string]any{down, up} {
		if err := c.Call(ctx, session, "Input.dispatchKeyEvent", e, nil); err != nil {
			return err
		}
	}
	return nil
}

// Screenshot captures the session's viewport as PNG bytes; the caller checks what they are.
func (c *Conn) Screenshot(ctx context.Context, session string) ([]byte, error) {
	var out struct {
		Data string `json:"data"`
	}
	if err := c.Call(ctx, session, "Page.captureScreenshot", map[string]string{"format": "png"}, &out); err != nil {
		return nil, err
	}
	data, err := base64.StdEncoding.DecodeString(out.Data)
	if err != nil || len(data) == 0 {
		return nil, fmt.Errorf("%w: Page.captureScreenshot", ErrMalformed)
	}
	return data, nil
}
