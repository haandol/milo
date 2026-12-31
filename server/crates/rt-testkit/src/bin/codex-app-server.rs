//! A stand-in for the pinned `codex app-server` that speaks its newline-delimited JSON-RPC over the standard streams:
//! `initialize`, `thread/start`, `turn/start` and `turn/interrupt`, server requests, and the item, token usage, rate
//! limit and turn notifications. Each turn follows the plan. Like the server it stands in for, it handles one message at
//! a time.

use std::fs::OpenOptions;
use std::io::{Write, stdin, stdout};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::Duration;

use jsjson::{Object, Value, arr, obj};
use rt_testkit::codex_app_server::{Plan, Request, Turn, change};

/// One byte more than a message may have.
const FLOOD: usize = 16 * 1024 * 1024 + 1;

const THREAD: &str = "thread-1";

fn main() {
    let path = std::env::args().nth(1).expect("the plan is named");
    let plan = std::fs::read(path).expect("the plan is there");
    let plan = jsjson::decode(&plan).expect("the plan is one");
    let mut server = Server { plan, turns: 0, current: None, asked: None };
    server.log(obj! { "pid" => std::process::id() });
    for line in stdin().lines() {
        let line = line.expect("the input is text");
        if let Ok(Value::Object(message)) = jsjson::parse(&line) {
            server.receive(message);
        }
    }
    server.log(obj! { "end" => true });
}

struct Server {
    plan: Plan,
    /// How many turns were started.
    turns: usize,
    /// The turn in progress.
    current: Option<String>,
    /// The turn that waits for the answer to its request.
    asked: Option<Turn>,
}

impl Server {
    fn log(&self, entry: Object) {
        append(&self.plan.log, format!("{}\n", entry.to_json()).as_bytes());
    }

    fn receive(&mut self, message: Object) {
        self.log(obj! { "received" => &message });
        let id = message.member("id").clone();
        match message.text("method").as_str() {
            "initialize" => {
                sleep(Duration::from_millis(self.plan.initialize_delay_ms));
                let server = obj! {
                    "userAgent" => "stub", "codexHome" => "/codex-state", "platformFamily" => "unix",
                    "platformOs" => "linux",
                };
                send(obj! { "id" => id, "result" => server });
            }
            "thread/start" => send(obj! { "id" => id, "result" => obj! { "thread" => obj! { "id" => THREAD } } }),
            "turn/start" if !self.plan.silent => self.start(id),
            "turn/interrupt" => {
                send(obj! { "id" => id, "result" => Object::new() });
                if let Some(turn) = self.current.take() {
                    notify("turn/completed", obj! { "turn" => turn_state(&turn, "interrupted") });
                }
            }
            "" => {
                if let Some(turn) = self.asked.take() {
                    self.log(obj! { "response" => message });
                    if turn.request == Some(Request::Tool) {
                        self.finish(&turn);
                    }
                }
            }
            _ => {}
        }
    }

    fn start(&mut self, id: Value) {
        let turn = self.plan.turns[self.turns.min(self.plan.turns.len() - 1)].clone();
        self.turns += 1;
        let name = format!("turn-{}", self.turns);
        notify("turn/started", obj! { "turn" => turn_state(&name, "inProgress") });
        send(obj! { "id" => id, "result" => obj! { "turn" => turn_state(&name, "inProgress") } });
        self.current = Some(name.clone());
        for (path, content) in &turn.write {
            std::fs::write(path, content).expect("the workspace is writable");
        }
        if let Some(path) = &turn.background {
            self.start_background(path);
        }
        if turn.stall {
            report_usage(&name, &turn);
            return;
        }
        if turn.flood {
            let _ = stdout().write_all(&vec![b'x'; FLOOD]);
            return;
        }
        match turn.request {
            Some(request) => {
                self.ask(request);
                self.asked = Some(turn);
            }
            None => self.finish(&turn),
        }
    }

    fn start_background(&self, path: &str) {
        let helper = std::env::current_exe().expect("a program has a path").with_file_name("process-helper");
        #[expect(clippy::zombie_processes, reason = "it runs until the whole session is ended")]
        let background = Command::new(helper)
            .args(["append", path])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the background process starts");
        self.log(obj! { "background" => background.id() });
    }

    fn ask(&self, request: Request) {
        let method = match request {
            Request::UserInput => "item/tool/requestUserInput",
            Request::Approval => "item/commandExecution/requestApproval",
            Request::Tool => "item/tool/call",
        };
        let question = obj! { "id" => "q", "header" => "Choice", "question" => "Which file?" };
        let params = obj! {
            "threadId" => THREAD, "turnId" => Value::or_null(self.current.as_deref()), "itemId" => "item-1",
            "callId" => "call-1", "tool" => "lookup", "arguments" => Object::new(), "isBlocking" => true,
            "questions" => arr![question], "command" => "rm -rf /",
        };
        send(obj! { "id" => "server-1", "method" => method, "params" => params });
    }

    fn finish(&mut self, turn: &Turn) {
        let Some(name) = self.current.take() else { return };
        report_usage(&name, turn);
        if let Some(limits) = &turn.rate_limits {
            let params = obj! { "rateLimits" => limits };
            send(obj! { "method" => "account/rateLimits/updated", "params" => params });
        }
        let reasoning = obj! {
            "type" => "reasoning", "id" => format!("reasoning-{name}"), "summary" => arr!["private-reasoning-marker"],
            "content" => arr![],
        };
        notify("item/completed", obj! { "turnId" => &name, "item" => reasoning });
        let answer = turn.answer.clone().unwrap_or_else(|| change().into());
        let answer = obj! {
            "type" => "agentMessage", "id" => format!("message-{name}"), "text" => answer.to_json(),
            "phase" => "final_answer",
        };
        notify("item/completed", obj! { "turnId" => &name, "item" => answer });
        notify("turn/completed", obj! { "turn" => turn_state(&name, "completed") });
    }
}

fn report_usage(name: &str, turn: &Turn) {
    for (input, output) in &turn.usage {
        let total = obj! {
            "inputTokens" => *input, "outputTokens" => *output, "totalTokens" => input + output,
            "cachedInputTokens" => input / 5, "reasoningOutputTokens" => 0,
        };
        let last = obj! {
            "inputTokens" => 1, "outputTokens" => 1, "totalTokens" => 2, "cachedInputTokens" => 0,
            "reasoningOutputTokens" => 0,
        };
        let usage = obj! { "total" => total, "last" => last };
        notify("thread/tokenUsage/updated", obj! { "turnId" => name, "tokenUsage" => usage });
    }
}

fn turn_state(name: &str, status: &str) -> Object {
    obj! { "id" => name, "status" => status, "items" => arr![] }
}

fn notify(method: &str, params: Object) {
    send(obj! { "method" => method, "params" => params.with("threadId", THREAD) });
}

/// Writes one message. A client that is gone reads nothing more.
fn send(message: Object) {
    let mut out = stdout().lock();
    let _ = writeln!(out, "{}", message.to_json()).and_then(|()| out.flush());
}

fn append(path: &Path, bytes: &[u8]) {
    let mut file = OpenOptions::new().append(true).create(true).open(path).expect("the log can be opened");
    file.write_all(bytes).expect("the log can be written");
}
