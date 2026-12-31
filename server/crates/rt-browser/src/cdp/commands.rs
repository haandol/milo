//! The commands a UI test side drives the browser with. None of them evaluates script in the page.

use std::collections::HashSet;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ctx::Ctx;
use jsjson::{Object, Value, arr, obj};
use serde::Deserialize;

use super::{ATTACH, BROWSER, Connection, Failure, Result};

/// The event of each stage a page's load reaches.
pub const LIFECYCLE_EVENT: &str = "Page.lifecycleEvent";

/// The fixed screen and environment a page renders with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Emulation {
    pub width: i32,
    pub height: i32,
    pub device_scale_factor: f64,
    pub reduced_motion: bool,
    pub timezone: &'static str,
    pub locale: &'static str,
}

/// What the browser answers to a navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Navigation {
    /// The page loads as this loader.
    Loading(String),
    /// The address changed within the page, which loads nothing.
    WithinPage,
    /// The browser could not go there.
    Failed,
}

/// A DOM node: by its number in the session, or by the browser's own number of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Node {
    Id(i64),
    Backend(i64),
}

impl Node {
    fn params(self) -> Object {
        match self {
            Node::Id(id) => obj! { "nodeId" => id },
            Node::Backend(id) => obj! { "backendNodeId" => id },
        }
    }
}

/// The four corners of a box on the page, x then y of each.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad([f64; 8]);

impl Quad {
    fn corners(&self) -> impl Iterator<Item = (f64, f64)> + Clone {
        self.0.as_chunks::<2>().0.iter().map(|&[x, y]| (x, y))
    }

    /// The point between the corners.
    pub fn center(&self) -> (f64, f64) {
        let (x, y) = self.corners().fold((0.0, 0.0), |(x, y), corner| (x + corner.0, y + corner.1));
        (x / 4.0, y / 4.0)
    }

    /// Whether the box takes any room.
    pub fn takes_room(&self) -> bool {
        let next = self.corners().cycle().skip(1);
        let doubled: f64 = self.corners().zip(next).map(|(a, b)| a.0 * b.1 - b.0 * a.1).sum();
        doubled.abs() > 0.5
    }
}

/// A key as the browser is told of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    name: &'static str,
    code: &'static str,
    number: i32,
    /// What the key types, if anything.
    text: &'static str,
    /// The keys held down with it, as the protocol's bits.
    modifiers: i32,
    /// The editing commands the key runs, for a shortcut the platform does not map by itself.
    commands: &'static [&'static str],
}

impl Key {
    pub const ENTER: Key = Key { text: "\r", ..Key::named("Enter", 13) };
    pub const TAB: Key = Key::named("Tab", 9);
    pub const ESCAPE: Key = Key::named("Escape", 27);
    pub const BACKSPACE: Key = Key::named("Backspace", 8);
    pub const SPACE: Key = Key { name: " ", text: " ", ..Key::named("Space", 32) };
    pub const ARROW_UP: Key = Key::named("ArrowUp", 38);
    pub const ARROW_DOWN: Key = Key::named("ArrowDown", 40);
    pub const ARROW_LEFT: Key = Key::named("ArrowLeft", 37);
    pub const ARROW_RIGHT: Key = Key::named("ArrowRight", 39);

    /// Control and A: selects the content of the focused field. With Control held the key types nothing.
    pub const SELECT_ALL: Key = Key { name: "a", modifiers: 2, commands: &["selectAll"], ..Key::named("KeyA", 65) };

    /// A key that types nothing and is named as its place on the keyboard.
    const fn named(code: &'static str, number: i32) -> Key {
        Key { name: code, code, number, text: "", modifiers: 0, commands: &[] }
    }

    /// The parameters of one of the key's events.
    fn event(&self, kind: &str) -> Object {
        obj! {
            "type" => kind, "modifiers" => self.modifiers, "key" => self.name, "code" => self.code,
            "windowsVirtualKeyCode" => self.number, "nativeVirtualKeyCode" => self.number,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Version {
    product: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CreatedContext {
    browser_context_id: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CreatedTarget {
    target_id: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct TargetInfo {
    target_info: Target,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Target {
    url: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Navigated {
    loader_id: String,
    error_text: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Lifecycle {
    name: String,
    loader_id: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Document {
    root: Root,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Root {
    node_id: i64,
    backend_node_id: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AccessibilityTree {
    nodes: Vec<AccessibilityNode>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AccessibilityNode {
    ignored: bool,
    role: AccessibilityValue,
    name: AccessibilityValue,
    #[serde(rename = "backendDOMNodeId")]
    backend_node_id: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AccessibilityValue {
    value: Value,
}

impl AccessibilityValue {
    /// The value when it is a text.
    fn text(&self) -> Option<String> {
        self.value.as_js().map(|text| text.well_formed().into_owned())
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Selected {
    node_ids: Vec<i64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Quads {
    quads: Vec<Vec<f64>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Capture {
    data: String,
}

impl Connection {
    /// Sends a command whose result says nothing.
    async fn tell(
        &self,
        ctx: &Ctx,
        session: &str,
        method: &'static str,
        params: impl Into<Option<Object>>,
    ) -> Result<()> {
        self.request(ctx, session, method, params.into()).await.map(drop)
    }

    /// The browser's name and version; its first answer proves that the browser is up.
    pub async fn product(&self, ctx: &Ctx) -> Result<String> {
        self.call::<Version>(ctx, BROWSER, "Browser.getVersion", None).await.map(|version| version.product)
    }

    /// Asks the browser to close. The browser may close its pipe before it answers, which counts as closed.
    pub async fn close_browser(&self, ctx: &Ctx) -> Result<()> {
        match self.tell(ctx, BROWSER, "Browser.close", None).await {
            Err(Failure::Closed) => Ok(()),
            answer => answer,
        }
    }

    /// Creates a browser context with cookies and storage of its own and answers its id.
    pub async fn create_browser_context(&self, ctx: &Ctx) -> Result<String> {
        const METHOD: &str = "Target.createBrowserContext";
        let created: CreatedContext = self.call(ctx, BROWSER, METHOD, Object::new()).await?;
        present(METHOD, created.browser_context_id)
    }

    /// Closes a browser context and every page in it.
    pub async fn dispose_browser_context(&self, ctx: &Ctx, context: &str) -> Result<()> {
        self.tell(ctx, BROWSER, "Target.disposeBrowserContext", obj! { "browserContextId" => context }).await
    }

    /// Opens a page at an address in a browser context and answers the id of its target.
    pub async fn create_target(&self, ctx: &Ctx, context: &str, url: &str) -> Result<String> {
        const METHOD: &str = "Target.createTarget";
        let params = obj! { "url" => url, "browserContextId" => context };
        let created: CreatedTarget = self.call(ctx, BROWSER, METHOD, params).await?;
        present(METHOD, created.target_id)
    }

    /// Attaches to a target as a flattened session and answers the session, which is tracked from the reply on.
    pub async fn attach(&self, ctx: &Ctx, target: &str) -> Result<String> {
        let params = obj! { "targetId" => target, "flatten" => true };
        let attached: super::Attached = self.call(ctx, BROWSER, ATTACH, params).await?;
        present(ATTACH, attached.session_id)
    }

    /// The address a target shows now.
    pub async fn url(&self, ctx: &Ctx, target: &str) -> Result<String> {
        let info = self.call::<TargetInfo>(ctx, BROWSER, "Target.getTargetInfo", obj! { "targetId" => target });
        info.await.map(|info| info.target_info.url)
    }

    /// Turns on what the page's commands and events need: the page, lifecycle, DOM and accessibility domains.
    pub async fn enable_page(&self, ctx: &Ctx, session: &str) -> Result<()> {
        self.tell(ctx, session, "Page.enable", None).await?;
        self.tell(ctx, session, "Page.setLifecycleEventsEnabled", obj! { "enabled" => true }).await?;
        self.tell(ctx, session, "DOM.enable", None).await?;
        self.tell(ctx, session, "Accessibility.enable", None).await
    }

    /// Fixes the page's screen size, reduced motion, time zone and locale.
    pub async fn emulate(&self, ctx: &Ctx, session: &str, emulation: &Emulation) -> Result<()> {
        let screen = obj! {
            "width" => emulation.width, "height" => emulation.height,
            "deviceScaleFactor" => emulation.device_scale_factor, "mobile" => false,
        };
        self.tell(ctx, session, "Emulation.setDeviceMetricsOverride", screen).await?;
        let motion = if emulation.reduced_motion { "reduce" } else { "no-preference" };
        let features = arr![obj! { "name" => "prefers-reduced-motion", "value" => motion }];
        self.tell(ctx, session, "Emulation.setEmulatedMedia", obj! { "features" => features }).await?;
        let zone = obj! { "timezoneId" => emulation.timezone };
        self.tell(ctx, session, "Emulation.setTimezoneOverride", zone).await?;
        self.tell(ctx, session, "Emulation.setLocaleOverride", obj! { "locale" => emulation.locale }).await
    }

    /// Takes the session's page to an address.
    pub async fn navigate(&self, ctx: &Ctx, session: &str, url: &str) -> Result<Navigation> {
        let navigated: Navigated = self.call(ctx, session, "Page.navigate", obj! { "url" => url }).await?;
        Ok(match navigated {
            Navigated { error_text, .. } if !error_text.is_empty() => Navigation::Failed,
            Navigated { loader_id, .. } if loader_id.is_empty() => Navigation::WithinPage,
            Navigated { loader_id, .. } => Navigation::Loading(loader_id),
        })
    }

    /// Waits until the page reached a stage of its load (`load` and the like): as the loader, or as any with None.
    pub async fn wait_lifecycle(&self, ctx: &Ctx, session: &str, stage: &str, loader: Option<&str>) -> Result<()> {
        let reached = self.wait(ctx, session, LIFECYCLE_EVENT, |params| {
            jsjson::decode::<Lifecycle>(params.get().as_bytes())
                .is_ok_and(|event| event.name == stage && loader.is_none_or(|loader| event.loader_id == loader))
        });
        reached.await.map(drop)
    }

    /// The root node of the session's page.
    pub async fn document(&self, ctx: &Ctx, session: &str) -> Result<Node> {
        const METHOD: &str = "DOM.getDocument";
        let document: Document = self.call(ctx, session, METHOD, obj! { "depth" => 0 }).await?;
        match document.root {
            Root { node_id: 0, backend_node_id: 0 } => Err(Failure::Malformed(METHOD)),
            Root { node_id: 0, backend_node_id } => Ok(Node::Backend(backend_node_id)),
            Root { node_id, .. } => Ok(Node::Id(node_id)),
        }
    }

    /// The distinct DOM nodes under a root with this accessible name and, unless it is None, this role. When there is none,
    /// those of the role, or of the [`WITH_ICONS`], whose name differs from it by the glyphs of an icon font alone: a
    /// browser takes the text that a style sheet generates into the name. Left out are nodes the accessibility tree ignores,
    /// nodes without a DOM node, and text: the nodes that repeat the name of the element holding them.
    pub async fn query_accessible(
        &self,
        ctx: &Ctx,
        session: &str,
        root: Node,
        role: Option<&str>,
        name: &str,
    ) -> Result<Vec<Node>> {
        let mut params = root.params().with("accessibleName", name);
        if let Some(role) = role {
            params.set("role", role);
        }
        let named = self.query_tree(ctx, session, params, |_| true).await?;
        let name = without_glyphs(name);
        if !named.is_empty() || name.is_empty() {
            return Ok(named);
        }
        let is_named =
            |node: &AccessibilityNode| node.name.text().is_some_and(|text| without_glyphs(&text) == name);
        let mut found = Vec::new();
        // One role at a time: without one the browser answers with every node of the page, which on a long page is more than
        // a message may hold.
        for role in role.as_ref().map_or(WITH_ICONS, std::slice::from_ref) {
            found.extend(self.query_tree(ctx, session, root.params().with("role", *role), is_named).await?);
        }
        Ok(found)
    }

    /// The distinct DOM nodes of the elements that the parameters find in the accessibility tree and the test accepts.
    async fn query_tree(
        &self,
        ctx: &Ctx,
        session: &str,
        params: Object,
        accepts: impl Fn(&AccessibilityNode) -> bool,
    ) -> Result<Vec<Node>> {
        let tree: AccessibilityTree = self.call(ctx, session, "Accessibility.queryAXTree", params).await?;
        let elements = tree.nodes.iter().filter(|node| {
            let is_text = matches!(node.role.text().as_deref(), Some("StaticText" | "InlineTextBox"));
            !node.ignored && !is_text && accepts(node)
        });
        Ok(distinct(elements.map(|node| node.backend_node_id)).map(Node::Backend).collect())
    }

    /// The accessible names in the page's accessibility tree that are text, in the tree's order, without those of
    /// ignored nodes and empty ones.
    pub async fn accessible_names(&self, ctx: &Ctx, session: &str) -> Result<Vec<String>> {
        let tree: AccessibilityTree = self.call(ctx, session, "Accessibility.getFullAXTree", Object::new()).await?;
        let names = tree.nodes.iter().filter(|node| !node.ignored).filter_map(|node| node.name.text());
        Ok(names.filter(|name| !name.is_empty()).collect())
    }

    /// The nodes under a root that a selector matches. Only a node with a number in the session is such a root.
    pub async fn query_selector_all(
        &self,
        ctx: &Ctx,
        session: &str,
        root: Node,
        selector: &str,
    ) -> Result<Vec<Node>> {
        const METHOD: &str = "DOM.querySelectorAll";
        let Node::Id(id) = root else { return Err(Failure::Malformed(METHOD)) };
        let params = obj! { "nodeId" => id, "selector" => selector };
        let selected: Selected = self.call(ctx, session, METHOD, params).await?;
        Ok(distinct(selected.node_ids).map(Node::Id).collect())
    }

    /// Scrolls a node into the viewport when it is not already there.
    pub async fn scroll_into_view(&self, ctx: &Ctx, session: &str, node: Node) -> Result<()> {
        self.tell(ctx, session, "DOM.scrollIntoViewIfNeeded", node.params()).await
    }

    pub async fn focus(&self, ctx: &Ctx, session: &str, node: Node) -> Result<()> {
        self.tell(ctx, session, "DOM.focus", node.params()).await
    }

    /// The boxes a node's content takes on the page, without those that are not four corners.
    pub async fn content_quads(&self, ctx: &Ctx, session: &str, node: Node) -> Result<Vec<Quad>> {
        let answer: Quads = self.call(ctx, session, "DOM.getContentQuads", node.params()).await?;
        Ok(answer.quads.into_iter().filter_map(|quad| quad.try_into().ok()).map(Quad).collect())
    }

    /// Moves the mouse to a point and clicks the left button there.
    pub async fn click(&self, ctx: &Ctx, session: &str, (x, y): (f64, f64)) -> Result<()> {
        const METHOD: &str = "Input.dispatchMouseEvent";
        self.tell(ctx, session, METHOD, obj! { "type" => "mouseMoved", "x" => x, "y" => y }).await?;
        for (kind, buttons) in [("mousePressed", 1), ("mouseReleased", 0)] {
            let event = obj! {
                "type" => kind, "x" => x, "y" => y, "button" => "left", "buttons" => buttons, "clickCount" => 1,
            };
            self.tell(ctx, session, METHOD, event).await?;
        }
        Ok(())
    }

    /// Types a text into the focused element as one input.
    pub async fn insert_text(&self, ctx: &Ctx, session: &str, text: &str) -> Result<()> {
        self.tell(ctx, session, "Input.insertText", obj! { "text" => text }).await
    }

    /// Presses a key and releases it.
    pub async fn press(&self, ctx: &Ctx, session: &str, key: &Key) -> Result<()> {
        const METHOD: &str = "Input.dispatchKeyEvent";
        let mut down = key.event(if key.text.is_empty() { "rawKeyDown" } else { "keyDown" });
        if !key.text.is_empty() {
            down.set("text", key.text).set("unmodifiedText", key.text);
        }
        if !key.commands.is_empty() {
            down.set("commands", key.commands.iter().copied().collect::<Value>());
        }
        self.tell(ctx, session, METHOD, down).await?;
        self.tell(ctx, session, METHOD, key.event("keyUp")).await
    }

    /// Captures the session's viewport as PNG bytes; the caller checks what they are.
    pub async fn screenshot(&self, ctx: &Ctx, session: &str) -> Result<Vec<u8>> {
        const METHOD: &str = "Page.captureScreenshot";
        let capture: Capture = self.call(ctx, session, METHOD, obj! { "format" => "png" }).await?;
        let image = STANDARD.decode(capture.data).ok().filter(|image| !image.is_empty());
        image.ok_or(Failure::Malformed(METHOD))
    }
}

/// An id the browser must have answered.
fn present(method: &'static str, id: String) -> Result<String> {
    if id.is_empty() { Err(Failure::Malformed(method)) } else { Ok(id) }
}

/// The roles of what people operate or find their way by, which show an icon beside their text; those of the fields for
/// dates, times and colors are Chromium's own.
const WITH_ICONS: &[&str] = &[
    "button",
    "link",
    "heading",
    "tab",
    "menuitem",
    "option",
    "checkbox",
    "radio",
    "switch",
    "textbox",
    "searchbox",
    "combobox",
    "listbox",
    "spinbutton",
    "slider",
    "Date",
    "DateTime",
    "InputTime",
    "ColorWell",
];

/// A name without the characters an icon font draws its glyphs for, which are of private use and mean nothing by themselves,
/// and with single spaces between its words.
fn without_glyphs(name: &str) -> String {
    let is_private = |character| matches!(character, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{10ffff}');
    let words = name.split(|character: char| character.is_whitespace() || is_private(character));
    words.filter(|word| !word.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The numbers that name a node, each once and in order.
fn distinct(ids: impl IntoIterator<Item = i64>) -> impl Iterator<Item = i64> {
    let mut seen = HashSet::new();
    ids.into_iter().filter(move |id| *id > 0 && seen.insert(*id))
}
