//! The application of the ledger of `phases` and its UI tests: only the declared account signs in, and the candidate's
//! dashboard has a button the base's lacks. A side's browser is the testkit's stand-in.

use std::path::Path;
use std::sync::Arc;

use cruntime::{RuntimeWorkInput, RuntimeWorkInputPhase as Phase};
use rt_process::ExitResult;
use rt_testkit::browser::{Browser, Element, Page, State};
use serde_json::{Value, json};

use super::app_server::Turn;
use super::json::typed;
use super::phases::{phase_work, write_probes};
use super::work::completed;
use super::{Action, Harness, Setup};

const PORT: i64 = 4100;
pub const USERNAME: &str = "member@example.test";
pub const PASSWORD: &str = "s3cret-local-pass";

/// The evaluation of the finished ledger with the UI test lane on, and all four hooks, of which a side runs only
/// `afterCreate`.
pub fn ui_work() -> RuntimeWorkInput {
    let mut work = phase_work(Phase::Evaluate, "after");
    work.remaining_ms = 600_000.0;
    let field = |name: &str| json!({"by": "name", "name": name});
    work.run.profile.factory = typed(json!({
        "hooks": {
            "afterCreate": "touch hook-ran", "beforeRun": "touch before-run", "afterRun": "touch after-run",
            "beforeRemove": "touch before-remove",
        },
        "preview": {"command": ["node", "app.mjs"], "port": PORT, "readySeconds": 1, "routes": ["/", "/dashboard"]},
        "uiTest": {
            "seed": ["node", "seed.mjs"], "seedSeconds": 1,
            "accounts": {"member": {"username": USERNAME, "password": PASSWORD}},
            "login": {
                "route": "/login", "username": field("Email"), "password": field("Password"),
                "submit": {"by": "role", "role": "button", "name": "Sign in"},
                "success": {"kind": "path", "route": "/dashboard"},
            },
        },
    }));
    work
}

/// A UI test for each scenario of the ledger, the first one signed in.
pub fn ui_tests() -> Value {
    let shows = |text: &str| json!({"action": "expect", "assert": {"kind": "text", "text": text}});
    let shot = |label: &str| json!({"action": "screenshot", "label": label});
    json!([
        {"scenarioId": "balance-after", "account": "member", "steps": [shows("Welcome"), shot("dashboard")]},
        {"scenarioId": "notes-kept", "steps": [{"action": "goto", "route": "/"}, shows("Orders"), shot("home")]},
    ])
}

/// Writes the probes of the ledger and those UI tests, each in a file named after its scenario.
pub fn write_ui_tests(turn: &Turn) -> Value {
    for test in ui_tests().as_array().unwrap() {
        let name = test["scenarioId"].as_str().unwrap();
        turn.write(&format!(".milo-evaluation/ui/{name}.json"), &test.to_string());
    }
    write_probes(turn)
}

/// The application of a side.
fn shop(is_candidate: bool) -> impl Fn(&str, &State) -> Page + Send + Sync {
    let button = |name| Element { role: "button", name, ..Element::default() };
    let field = |name| Element { role: "textbox", name, ..Element::default() };
    move |route, state| match (route, state.cookies.get("user")) {
        ("/", _) => Page { texts: vec!["Orders".to_owned()], ..Page::default() },
        ("/dashboard", Some(user)) => Page {
            texts: vec![format!("Welcome, {user}")],
            elements: is_candidate.then(|| button("New order")).into_iter().collect(),
            ..Page::default()
        },
        ("/login" | "/dashboard", _) => {
            let mut submit = button("Sign in");
            submit.click = Some(Box::new(|typed, state| {
                let typed = |name: &str| typed.get(name).map(String::as_str);
                if (typed("Email"), typed("Password")) != (Some(USERNAME), Some(PASSWORD)) {
                    return Some("/login".to_owned());
                }
                state.cookies.insert("user".to_owned(), USERNAME.to_owned());
                Some("/dashboard".to_owned())
            }));
            Page {
                route: Some("/login".to_owned()),
                elements: vec![field("Email"), field("Password"), submit],
                ..Page::default()
            }
        }
        _ => Page { texts: vec!["Not found".to_owned()], ..Page::default() },
    }
}

/// The stand-in of one side's process.
pub struct Side {
    pub is_candidate: bool,
    /// None ends the process before its browser starts.
    pub browser: Option<Browser>,
    /// How the process ends.
    pub end: ExitResult,
}

/// A harness whose models follow the actions and whose UI test sides have a browser: `ui-base` and `ui-candidate` among
/// its events.
pub fn stand(work: &RuntimeWorkInput, actions: impl IntoIterator<Item = Action>) -> Harness {
    browse(Setup::default().build().follow(work, actions), |_| {})
}

/// Gives the UI test sides of a harness their browsers, each of which `vary` may change as its side starts.
pub fn browse(harness: Harness, vary: impl Fn(&mut Side) + Send + Sync + 'static) -> Harness {
    let (other, vary) = (harness.host.command_handler(), Arc::new(vary));
    harness.host.on_command(move |host, ctx, command, mut files| {
        let (other, vary) = (other.clone(), vary.clone());
        async move {
            let (Some(replies), Some(commands)) = (files.pop(), files.pop()) else {
                return other(host, ctx, (command, files)).await;
            };
            let is_candidate = is_candidate(&command.workspace);
            host.event(if is_candidate { "ui-candidate" } else { "ui-base" });
            let browser = Browser::new(PORT, shop(is_candidate));
            let mut side = Side { is_candidate, browser: Some(browser), end: completed("") };
            vary(&mut side);
            match side.browser {
                Some(browser) => browser.serve(commands, replies).await,
                None => drop((commands, replies)),
            }
            Ok(side.end)
        }
    });
    harness
}

/// Whether a side's workspace is the candidate's, which the name of the side's directory says.
fn is_candidate(workspace: &Path) -> bool {
    let side = workspace.parent().and_then(Path::file_name).and_then(|name| name.to_str());
    side.is_some_and(|name| name.starts_with("ui-candidate-"))
}
