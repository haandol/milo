//! A stand-in for headless Chromium on its `--remote-debugging-pipe`, for tests of UI test sides: it answers the DevTools
//! commands a side sends with the pages an application describes, with browser contexts that have cookies of their own,
//! and records what it was asked. It runs in the test's own process, and never a real browser or a page's script.

use std::collections::{BTreeMap, HashMap};
use std::os::fd::OwnedFd;
use std::sync::{Mutex, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jsjson::{Object, Value, arr, obj};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::pipe::{Receiver, Sender};

/// The signature of a PNG, the start of every capture the stand-in answers.
pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// The application the browser shows: the page of a route in a browser context's state.
pub type App = Box<dyn Fn(&str, &State) -> Page + Send + Sync>;

/// What a click does with what was typed into the page's elements, by their names, and the browser context's state. It
/// answers the route the page loads next, or None to stay.
pub type Click = Box<dyn Fn(&BTreeMap<String, String>, &mut State) -> Option<String> + Send + Sync>;

/// One browser context's state.
#[derive(Default)]
pub struct State {
    pub cookies: BTreeMap<String, String>,
}

/// What a route shows. The elements are laid out one under the other.
#[derive(Default)]
pub struct Page {
    /// Where the page ends up, a redirect; None is the route asked for.
    pub route: Option<String>,
    /// The static texts the accessibility tree names.
    pub texts: Vec<String>,
    pub elements: Vec<Element>,
}

/// One element of a page.
#[derive(Default)]
pub struct Element {
    pub role: &'static str,
    pub name: &'static str,
    pub test_id: Option<&'static str>,
    /// A hidden element takes no box and the accessibility tree ignores it.
    pub hidden: bool,
    pub click: Option<Click>,
}

/// Answers one side's DevTools commands.
pub struct Browser {
    app: App,
    /// The application's origin: a navigation elsewhere fails.
    origin: String,
    /// The browser's name and version.
    pub product: String,
    /// The PNG a capture of a route answers; None answers a small one that names the route.
    pub capture: Option<Box<dyn Fn(&str) -> Vec<u8> + Send + Sync>>,
    /// Writes bytes that are not JSON, a reply to an id never asked and an event of an unknown session before every
    /// reply.
    pub noise: bool,
    /// The methods the browser never answers.
    pub hang: Vec<&'static str>,
    /// The methods the browser refuses.
    pub fail: Vec<&'static str>,
    /// The methods the browser ends at without an answer: it closes its pipes as a crashed browser does.
    pub crash: Vec<&'static str>,
    methods: Mutex<Vec<String>>,
}

/// What a browser that was started holds.
#[derive(Default)]
struct Running {
    contexts: HashMap<String, State>,
    targets: HashMap<String, Target>,
    /// The target of each attached session.
    sessions: HashMap<String, String>,
    numbered: usize,
}

struct Target {
    id: String,
    context: String,
    session: String,
    url: String,
    route: String,
    page: Page,
    /// What was typed, by the element's place on the page.
    typed: HashMap<usize, String>,
    focused: Option<usize>,
    /// The focused element's content is selected.
    selected: bool,
    loads: usize,
}

/// What the browser answers to a command.
enum Answer {
    Result(Object),
    /// The result, then the event of the page's load that follows it.
    Loading(Object, Object),
    /// The method, or what its parameters name, does not exist.
    Unknown,
    Closing,
}

// The numbers of the nodes: the document's, and those from which the elements are counted, by session, by browser, and
// for the text each holds. The text takes the element's box, as a real page's text does.
const DOCUMENT: usize = 1;
const ELEMENTS: usize = 100;
const BACKEND_ELEMENTS: usize = 1000;
const BACKEND_TEXTS: usize = 5000;

/// The height an element takes on the page, of which its box is 40.
const ROW: usize = 50;

/// Whether an image is a capture the stand-in made of the route.
pub fn is_capture_of(image: &[u8], route: &str) -> bool {
    image == capture_of(route)
}

fn capture_of(route: &str) -> Vec<u8> {
    [PNG, route.as_bytes()].concat()
}

impl Browser {
    /// A browser that shows an application on a loopback port.
    pub fn new(port: i64, app: impl Fn(&str, &State) -> Page + Send + Sync + 'static) -> Browser {
        Browser {
            app: Box::new(app),
            origin: format!("http://127.0.0.1:{port}"),
            product: "HeadlessChrome/stand-in".to_owned(),
            capture: None,
            noise: false,
            hang: Vec::new(),
            fail: Vec::new(),
            crash: Vec::new(),
            methods: Mutex::default(),
        }
    }

    /// The methods the browser was asked for, in order.
    pub fn methods(&self) -> Vec<String> {
        self.methods.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Answers the commands from the one pipe on the other until the browser is asked to close or the commands end, and
    /// then closes both.
    pub async fn serve(&self, commands: OwnedFd, replies: OwnedFd) {
        let mut commands =
            BufReader::new(Receiver::from_owned_fd(commands).expect("the commands come from a pipe"));
        let mut replies = Sender::from_owned_fd(replies).expect("the replies go to a pipe");
        let mut running = Running::default();
        loop {
            let mut raw = Vec::new();
            let read = commands.read_until(0, &mut raw).await;
            let Some((0, body)) = raw.split_last().filter(|_| read.is_ok()) else { return };
            let Ok(Value::Object(command)) = jsjson::parse_bytes(body) else { continue };
            let method = command.text("method");
            self.methods.lock().unwrap_or_else(PoisonError::into_inner).push(method.clone());
            if self.crash.contains(&&*method) {
                return;
            }
            if self.hang.contains(&&*method) {
                continue;
            }
            let answer = if self.fail.contains(&&*method) {
                None
            } else {
                Some(self.answer(&mut running, &method, &command))
            };
            let closing = matches!(answer, Some(Answer::Closing));
            // A side that ended the connection reads nothing more.
            let _ = replies.write_all(&self.messages(&command, answer)).await;
            if closing {
                return;
            }
        }
    }

    /// The messages that answer a command; None refuses it.
    fn messages(&self, command: &Object, answer: Option<Answer>) -> Vec<u8> {
        let mut out = String::new();
        if self.noise {
            out += "not json\0{\"id\":987654321,\"result\":{}}\0";
            out +=
                "{\"method\":\"Page.lifecycleEvent\",\"sessionId\":\"unknown\",\"params\":{\"name\":\"load\"}}\0";
        }
        let mut reply = obj! { "id" => command.member("id") };
        if let Some(session) = command.string("sessionId") {
            reply.set("sessionId", session);
        }
        let mut event = None;
        match answer {
            Some(Answer::Result(result)) => reply.set("result", result),
            Some(Answer::Loading(result, loaded)) => {
                event = Some(loaded);
                reply.set("result", result)
            }
            Some(Answer::Closing) => reply.set("result", Object::new()),
            Some(Answer::Unknown) => reply.set("error", obj! { "code" => -32601, "message" => "wasn't found" }),
            None => reply.set("error", obj! { "code" => -32000, "message" => "refused" }),
        };
        for message in [Some(reply), event].into_iter().flatten() {
            out += &(Value::from(message).to_json() + "\0");
        }
        out.into_bytes()
    }

    fn answer(&self, running: &mut Running, method: &str, command: &Object) -> Answer {
        let none = Object::new();
        let params = command.object("params").unwrap_or(&none);
        let answer = match method.split_once('.') {
            Some(("Browser", _)) => self.answer_browser(method),
            Some(("Target", _)) => running.answer(method, params),
            _ => self.answer_page(running, &command.text("sessionId"), method, params),
        };
        answer.unwrap_or(Answer::Unknown)
    }

    fn answer_browser(&self, method: &str) -> Option<Answer> {
        match method {
            "Browser.getVersion" => Some(Answer::Result(obj! {
                "protocolVersion" => "1.3", "product" => &*self.product, "revision" => "0",
                "userAgent" => "stand-in", "jsVersion" => "0",
            })),
            "Browser.close" => Some(Answer::Closing),
            _ => None,
        }
    }

    /// Answers a command to a page's session; None when the page, or what the parameters name on it, does not exist.
    fn answer_page(&self, running: &mut Running, session: &str, method: &str, params: &Object) -> Option<Answer> {
        let target = running.targets.get_mut(running.sessions.get(session)?)?;
        let state = running.contexts.get_mut(&target.context)?;
        let result = match method {
            "Page.enable"
            | "Page.setLifecycleEventsEnabled"
            | "DOM.enable"
            | "Accessibility.enable"
            | "Emulation.setDeviceMetricsOverride"
            | "Emulation.setEmulatedMedia"
            | "Emulation.setTimezoneOverride"
            | "Emulation.setLocaleOverride" => Object::new(),
            "Page.navigate" => {
                let url = params.text("url");
                let Some(route) = url.strip_prefix(&self.origin).filter(|route| route.starts_with('/')) else {
                    return Some(Answer::Result(obj! {
                        "frameId" => "frame", "loaderId" => "", "errorText" => "net::ERR_BLOCKED_BY_CLIENT",
                    }));
                };
                let (loader, event) = self.load(target, state, route);
                return Some(Answer::Loading(obj! { "frameId" => "frame", "loaderId" => loader }, event));
            }
            "Input.dispatchMouseEvent" => {
                let next = target.click(params, state);
                if let Some(route) = next {
                    let (_, event) = self.load(target, state, &route);
                    return Some(Answer::Loading(Object::new(), event));
                }
                Object::new()
            }
            "Page.captureScreenshot" => {
                let image = match &self.capture {
                    Some(capture) => capture(&target.route),
                    None => capture_of(&target.route),
                };
                obj! { "data" => STANDARD.encode(image) }
            }
            _ => target.answer(method, params)?,
        };
        Some(Answer::Result(result))
    }

    /// Shows a route in the target's page and answers its loader and its load event.
    fn load(&self, target: &mut Target, state: &State, route: &str) -> (String, Object) {
        let page = (self.app)(route, state);
        target.route = page.route.clone().unwrap_or_else(|| route.to_owned());
        target.url = format!("{}{}", self.origin, target.route);
        target.page = page;
        target.typed.clear();
        (target.focused, target.selected) = (None, false);
        target.loads += 1;
        let loader = format!("loader-{}-{}", target.id, target.loads);
        let event = obj! {
            "method" => "Page.lifecycleEvent", "sessionId" => &*target.session,
            "params" => obj! {
                "frameId" => "frame", "loaderId" => &*loader, "name" => "load", "timestamp" => 1,
            },
        };
        (loader, event)
    }
}

impl Running {
    fn next(&mut self, kind: &str) -> String {
        self.numbered += 1;
        format!("{kind}-{}", self.numbered)
    }

    /// Answers a command about browser contexts and targets.
    fn answer(&mut self, method: &str, params: &Object) -> Option<Answer> {
        let context = params.text("browserContextId");
        let target = params.text("targetId");
        Some(Answer::Result(match method {
            "Target.createBrowserContext" => {
                let id = self.next("context");
                self.contexts.insert(id.clone(), State::default());
                obj! { "browserContextId" => id }
            }
            "Target.disposeBrowserContext" => {
                self.contexts.remove(&context)?;
                Object::new()
            }
            "Target.createTarget" => {
                self.contexts.get(&context)?;
                let id = self.next("target");
                let target = Target {
                    id: id.clone(),
                    context,
                    session: String::new(),
                    url: params.text("url"),
                    route: String::new(),
                    page: Page::default(),
                    typed: HashMap::new(),
                    focused: None,
                    selected: false,
                    loads: 0,
                };
                self.targets.insert(id.clone(), target);
                obj! { "targetId" => id }
            }
            "Target.attachToTarget" => {
                let session = self.next("session");
                self.targets.get_mut(&target)?.session = session.clone();
                self.sessions.insert(session.clone(), target);
                obj! { "sessionId" => session }
            }
            "Target.getTargetInfo" => {
                let target = self.targets.get(&target)?;
                obj! { "targetInfo" => obj! { "targetId" => &*target.id, "url" => &*target.url } }
            }
            _ => return None,
        }))
    }
}

impl Target {
    /// Answers a command about what the page shows and what is typed into it.
    fn answer(&mut self, method: &str, params: &Object) -> Option<Object> {
        let elements = self.page.elements.iter().enumerate();
        Some(match method {
            "DOM.getDocument" => {
                obj! { "root" => obj! { "nodeId" => DOCUMENT, "backendNodeId" => DOCUMENT } }
            }
            "Accessibility.queryAXTree" => {
                let name = params.text("accessibleName");
                let role = params.string("role").map(|role| role.well_formed().into_owned());
                let found = elements
                    .filter(|(_, own)| own.name == name && role.as_ref().is_none_or(|role| own.role == role));
                // The element's own text repeats its name.
                let nodes = found.flat_map(|(at, own)| {
                    [(BACKEND_ELEMENTS + at, own.role), (BACKEND_TEXTS + at, "StaticText")].map(|(node, role)| {
                        obj! {
                            "nodeId" => format!("ax-{node}"), "ignored" => own.hidden, "backendDOMNodeId" => node,
                            "role" => obj! { "type" => "role", "value" => role },
                            "name" => obj! { "type" => "computedString", "value" => own.name },
                        }
                    })
                });
                obj! { "nodes" => nodes.collect::<Value>() }
            }
            "Accessibility.getFullAXTree" => {
                let node = |ignored: bool, role: &str, name: &str| {
                    obj! {
                        "ignored" => ignored, "role" => obj! { "value" => role }, "name" => obj! { "value" => name },
                    }
                };
                let texts = self.page.texts.iter().map(|text| node(false, "StaticText", text));
                let elements = self.page.elements.iter().map(|own| node(own.hidden, own.role, own.name));
                obj! { "nodes" => texts.chain(elements).collect::<Value>() }
            }
            "DOM.querySelectorAll" => {
                let selector = params.text("selector");
                let found = elements
                    .filter(|(_, own)| own.test_id.is_some_and(|id| selector == format!("[data-testid=\"{id}\"]")));
                obj! { "nodeIds" => found.map(|(at, _)| ELEMENTS + at).collect::<Value>() }
            }
            "DOM.getContentQuads" => {
                let top = self.shown(params)? * ROW;
                let bottom = top + 40;
                obj! { "quads" => arr![arr![0, top, 200, top, 200, bottom, 0, bottom]] }
            }
            "DOM.scrollIntoViewIfNeeded" => {
                self.shown(params)?;
                Object::new()
            }
            "DOM.focus" => {
                (self.focused, self.selected) = (Some(self.shown(params)?), false);
                Object::new()
            }
            "Input.dispatchKeyEvent" => {
                let commands = params.array("commands").unwrap_or_default();
                self.selected |= commands.contains(&"selectAll".into());
                let deletes = params.text("key") == "Backspace" && params.text("type") != "keyUp";
                if let Some(focused) = self.focused.filter(|_| deletes && self.selected) {
                    self.typed.insert(focused, String::new());
                    self.selected = false;
                }
                Object::new()
            }
            "Input.insertText" => {
                if let Some(focused) = self.focused {
                    self.typed.entry(focused).or_default().push_str(&params.text("text"));
                }
                Object::new()
            }
            _ => return None,
        })
    }

    /// The place of the element a node parameter names, when it takes a box.
    fn shown(&self, params: &Object) -> Option<usize> {
        let (node, first) = match (params.number("nodeId"), params.number("backendNodeId")) {
            (Some(node), _) => (node as usize, ELEMENTS),
            (None, Some(node)) if node as usize >= BACKEND_TEXTS => (node as usize, BACKEND_TEXTS),
            (None, node) => (node? as usize, BACKEND_ELEMENTS),
        };
        let at = node.checked_sub(first)?;
        self.page.elements.get(at).filter(|element| !element.hidden).map(|_| at)
    }

    /// Clicks the element at a mouse event's height once the button is released, and answers the route it leads to.
    fn click(&self, params: &Object, state: &mut State) -> Option<String> {
        if params.text("type") != "mouseReleased" {
            return None;
        }
        let at = params.number("y")? as usize / ROW;
        let click = self.page.elements.get(at).filter(|element| !element.hidden)?.click.as_ref()?;
        let typed = self.typed.iter().map(|(at, text)| (self.page.elements[*at].name.to_owned(), text.clone()));
        click(&typed.collect(), state)
    }
}
