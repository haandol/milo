//! An app-server in the test's own process: it speaks the part of the JSON-RPC protocol the runner uses, and the test
//! answers each turn. It has no process that could be stopped while checks run.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use futures::future::BoxFuture;
use rt_codex::appserver::Session;
use rt_process::{ExitResult, OnStdout, Pid};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

use super::host::SessionCall;

/// One turn a test answers.
#[derive(Clone)]
pub struct Turn {
    pub workspace: PathBuf,
    /// The turn's input.
    pub text: String,
    /// The JSON Schema of the answer.
    pub schema: Value,
}

impl Turn {
    /// Writes a file as the turn's own work.
    pub fn write(&self, path: &str, content: &str) {
        write(&self.workspace, path, content);
    }
}

/// Writes a file below a directory, with the directories above it.
pub fn write(directory: &Path, path: &str, content: &str) {
    let path = directory.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// How a turn ends.
#[derive(Default)]
pub struct Reply {
    /// The final answer: a string as it is, anything else as its JSON.
    pub answer: Value,
    /// The turn's own input and output tokens; the server reports the thread's totals.
    pub usage: Option<(i64, i64)>,
    /// Reasoning the server streams, which the runner never keeps.
    pub reasoning: Option<&'static str>,
}

type Answer = Box<dyn Fn(Turn) -> BoxFuture<'static, Result<Reply>> + Send + Sync>;

/// Starts a server for a session.
pub fn open(ctx: Ctx, call: SessionCall, mut on_stdout: OnStdout, answer: Answer) -> Arc<dyn Session> {
    let (out, mut lines) = mpsc::unbounded_channel::<String>();
    let ended = watch::Sender::new(None);
    let mut end = ended.subscribe();
    let server = Arc::new(Server { call, answer, out, ended, state: Mutex::default() });
    let stopped = server.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = end.wait_for(Option::is_some) => break,
                _ = ctx.done() => stopped.finish(ExitResult { aborted: true, ..ExitResult::default() }),
                Some(line) = lines.recv() => on_stdout(line.as_bytes()),
            }
        }
    });
    Arc::new(InProcess(server))
}

struct InProcess(Arc<Server>);

struct Server {
    call: SessionCall,
    answer: Answer,
    out: mpsc::UnboundedSender<String>,
    ended: watch::Sender<Option<ExitResult>>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    turns: usize,
    totals: (i64, i64),
}

#[async_trait]
impl Session for InProcess {
    fn pid(&self) -> Option<Pid> {
        None
    }

    fn write(&self, data: String) -> bool {
        if self.0.ended.borrow().is_some() {
            return false;
        }
        for line in data.lines() {
            self.0.clone().receive(&serde_json::from_str(line).expect("the runner writes whole messages"));
        }
        true
    }

    fn end(&self) {
        self.0.finish(ExitResult { code: Some(0), ..ExitResult::default() });
    }

    fn stop(&self) {
        self.0.finish(ExitResult::default());
    }

    async fn wait(&self) -> ExitResult {
        let mut end = self.0.ended.subscribe();
        let ended = end.wait_for(Option::is_some).await.unwrap();
        ended.clone().unwrap()
    }
}

impl Server {
    /// Only the first end counts, and every end is a confirmed one.
    fn finish(&self, exit: ExitResult) {
        self.ended.send_if_modified(|ended| {
            let first = ended.is_none();
            ended.get_or_insert(ExitResult { terminated: true, ..exit });
            first
        });
    }

    fn send(&self, message: Value) {
        let _ = self.out.send(format!("{message}\n"));
    }

    fn notify(&self, method: &str, mut params: Value) {
        params["threadId"] = "thread-1".into();
        self.send(json!({"method": method, "params": params}));
    }

    fn receive(self: Arc<Server>, message: &Value) {
        let result = |result: Value| self.send(json!({"id": message["id"], "result": result}));
        match message["method"].as_str() {
            Some("initialize") => result(json!({"userAgent": "stub", "codexHome": "/codex-state"})),
            Some("thread/start") => result(json!({"thread": {"id": "thread-1"}})),
            Some("turn/interrupt") => result(json!({})),
            Some("turn/start") => {
                let id = {
                    let mut state = self.state.lock().unwrap();
                    state.turns += 1;
                    format!("turn-{}", state.turns)
                };
                let started = json!({"turn": {"id": id, "status": "inProgress", "items": []}});
                result(started.clone());
                self.notify("turn/started", started);
                let text = message["params"]["input"][0]["text"].as_str().unwrap().to_owned();
                let schema = message["params"]["outputSchema"].clone();
                let turn = Turn { workspace: self.call.workspace.clone(), text, schema };
                tokio::spawn(self.clone().turn(id, turn));
            }
            _ => {}
        }
    }

    async fn turn(self: Arc<Server>, id: String, turn: Turn) {
        let ended = |status: &str| json!({"turn": {"id": id, "status": status, "items": []}});
        let Ok(reply) = (self.answer)(turn).await else {
            return self.notify("turn/completed", ended("failed"));
        };
        let item = |item: Value| self.notify("item/completed", json!({"turnId": id, "item": item}));
        if let Some(reasoning) = reply.reasoning {
            item(json!({"type": "reasoning", "id": "reasoning", "summary": [reasoning]}));
        }
        let answer = reply.answer.as_str().map_or_else(|| reply.answer.to_string(), str::to_owned);
        item(json!({"type": "agentMessage", "id": "message", "text": answer}));
        if let Some((input, output)) = reply.usage {
            let totals = {
                let totals = &mut self.state.lock().unwrap().totals;
                *totals = (totals.0 + input, totals.1 + output);
                *totals
            };
            let total = json!({
                "inputTokens": totals.0, "outputTokens": totals.1, "totalTokens": totals.0 + totals.1,
            });
            self.notify(
                "thread/tokenUsage/updated",
                json!({"turnId": id, "tokenUsage": {"total": total, "last": total}}),
            );
        }
        self.notify("turn/completed", ended("completed"));
    }
}
