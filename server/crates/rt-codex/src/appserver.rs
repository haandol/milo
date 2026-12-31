//! Drives `codex app-server` of the pinned release ([`cruntime::CODEX_VERSION`]): newline-delimited JSON-RPC over the
//! process's standard streams.
//!
//! It relies on these facts of the protocol: `initialize`, then the `initialized` notification; `thread/start` (`cwd`,
//! `ephemeral`, `approvalPolicy`), which answers `thread.id`; `turn/start` (`threadId`, text `input`, `outputSchema`),
//! which answers `turn.id`; `turn/interrupt`; and the notifications `turn/started`, `item/completed` (the text of an
//! `agentMessage`), `turn/completed` (`turn.status`), `thread/tokenUsage/updated` (the absolute `tokenUsage.total`) and
//! `account/rateLimits/updated`. The server's requests for approvals and user input are always refused, and dynamic tool
//! calls receive a failure. Error text from the server never leaves the runtime: every failure of the protocol is
//! `tool_unavailable`.

mod connection;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use cruntime::{ProbeFailureStage, RuntimeWorkResultRateLimits, RuntimeWorkResultUsage};
use ctx::Ctx;
use futures::future::BoxFuture;
use jsjson::{Object, Value, arr, obj};
use rt_process::watch::{Wait, Watch};
use rt_process::{ExitResult, Handle, OnStdout, Pid, pause_tree, resume_tree};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout};

use crate::output::{ThreadTokenTotals, is, merge_rate_limits, text};
use connection::{Connection, Peer, unavailable};

/// How long the startup handshake (`initialize`, `thread/start`) may wait even when the configured response wait is
/// shorter: a fresh session can page in the Codex binary lazily on its first start, which its later requests no longer
/// pay.
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a server that read the end of its input has to exit on its own before it is stopped.
const GRACEFUL_EXIT: Duration = Duration::from_secs(2);

/// A started app-server process whose input stays open. A sandbox launcher starts one under its own command, arguments
/// and environment.
#[async_trait]
pub trait Session: Send + Sync {
    /// The process leader, whose tree is stopped while trusted checks run; None when the session has no process of its
    /// own to stop.
    fn pid(&self) -> Option<Pid>;
    /// Writes to the process's input without waiting; answers false once the input is closed.
    fn write(&self, data: String) -> bool;
    /// Closes the process's input.
    fn end(&self);
    /// Stops the process group.
    fn stop(&self);
    /// How the process ended, once it and its group are gone or the termination window passed.
    async fn wait(&self) -> ExitResult;
}

#[async_trait]
impl Session for Handle {
    fn pid(&self) -> Option<Pid> {
        Some(self.pid())
    }

    fn write(&self, data: String) -> bool {
        self.write(data)
    }

    fn end(&self) {
        self.end();
    }

    fn stop(&self) {
        self.stop();
    }

    async fn wait(&self) -> ExitResult {
        self.wait().await
    }
}

/// Starts the app-server session. Its standard output goes to the callback from the first byte, one chunk at a time and
/// never from inside [`Session::write`]. The context is the conversation's: a session started under it is stopped as
/// aborted when it ends.
pub type Opener<'a> = Box<dyn FnOnce(Ctx, OnStdout) -> BoxFuture<'a, Result<Arc<dyn Session>>> + Send + 'a>;

/// One completed turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Turn {
    /// 1 for the first turn of the session.
    pub number: i64,
    /// The turn's final answer.
    pub text: String,
    /// No further turn may follow, whatever the answer to this one.
    pub last: bool,
}

/// What happens after each completed turn.
#[async_trait]
pub trait AfterTurn: Send {
    /// Is called while every process of the session is stopped, so trusted checks see a tree nothing else can touch. It
    /// answers the next turn's input, or None to end the session; an error ends the session and is returned once the
    /// session is confirmed gone.
    async fn after_turn(&mut self, ctx: &Ctx, turn: Turn) -> Result<Option<String>>;
}

/// Receives the usage of a conversation known so far; None until the thread's first token report.
pub type OnUsage = Box<dyn Fn(Option<&RuntimeWorkResultUsage>) + Send + Sync>;

/// A clock, in milliseconds since the epoch.
pub type Clock = Box<dyn Fn() -> i64 + Send + Sync>;

/// One conversation's input, limits and callbacks.
pub struct Options<'a> {
    pub open: Opener<'a>,
    /// The first turn's input.
    pub prompt: String,
    /// Constrains each turn's final answer.
    pub output_schema: Option<Value>,
    pub max_turns: i64,
    /// Receives how long a turn in progress has had the server write nothing, for the conductor step to judge a stall
    /// by; a stall it orders ends the turn as stalled. No turn is timed for a stall here.
    pub watch: Option<Watch>,
    /// How long every request waits for its response. The startup handshake waits at least [`STARTUP_TIMEOUT`], within
    /// the deadline.
    pub read_timeout: Duration,
    /// The time after which no turn starts.
    pub deadline: Instant,
    pub after_turn: &'a mut dyn AfterTurn,
    /// Is called whenever the usage changes. A caller keeps the usage for a round that ends with an error. It is called
    /// from the session's output and returns promptly.
    pub on_usage: Option<OnUsage>,
    /// The clock rate limits are observed with; None is the system's.
    pub now: Option<Clock>,
}

/// How a conversation ended.
#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    /// How the session ended, without any output. Its code is 0 only when this client ended the session on purpose.
    pub exit: ExitResult,
    /// The final answer of the last completed turn, or empty.
    pub text: String,
    /// The thread's absolute totals, each report counted once, with the turns started; None when the server reported
    /// none.
    pub usage: Option<RuntimeWorkResultUsage>,
    pub rate_limits: Option<RuntimeWorkResultRateLimits>,
    /// The turns started on the thread.
    pub turns: i64,
    /// The last turn asked for user input or an approval and was ended without either.
    pub input_requested: bool,
    /// The caller's [`AfterTurn`] ran for the last turn.
    pub reviewed: bool,
}

/// Runs one thread of the app-server: the prompt first, then the input `after_turn` answers, until it ends the session,
/// the turn limit, the deadline, a stall, a refused input request, the end of the server or the end of the context.
///
/// The server is always stopped before this returns, and `exit.terminated` says whether that was confirmed. An error of
/// the session's requests or of `after_turn` is returned only once the session is confirmed gone; otherwise the
/// unconfirmed conversation is returned without it, as the unconfirmed end decides the outcome. A request the end of the
/// context or the deadline left without a response is no error: `exit` says what ended the conversation. A session that
/// cannot be started returns the opener's error. The conversation is awaited to its end: dropping it leaves the server running.
pub async fn converse(ctx: &Ctx, options: Options<'_>) -> Result<Conversation> {
    let thread = Arc::new(Thread {
        watch: options.watch,
        on_usage: options.on_usage,
        now: options.now.unwrap_or_else(|| Box::new(base::system_now)),
        state: Mutex::default(),
        woken: Notify::new(),
    });
    let (connection, session, end) = Connection::open(ctx, options.open, thread.clone()).await?;
    let mut talk = Talk {
        thread: &thread,
        connection: &connection,
        session: &*session,
        output_schema: options.output_schema,
        max_turns: options.max_turns,
        read_timeout: options.read_timeout,
        deadline: options.deadline,
        text: String::new(),
        timed_out: false,
        on_purpose: false,
        paused: false,
        input_requested: false,
        reviewed: false,
    };
    let mut talked = talk.run(ctx, options.prompt, options.after_turn).await;
    let Talk { text, mut timed_out, on_purpose, paused, input_requested, reviewed, deadline, .. } = talk;
    // What `after_turn` fails with is its own error.
    if talked.is_err() && !on_purpose {
        let is_late = Instant::now() >= deadline;
        if is_late || ctx.is_ended() {
            talked = Ok(());
        }
        timed_out |= is_late;
    }
    thread.state().end_wait();
    let ended = thread.state().ended;
    let ending = shut_down(&*session, end, ended, paused).await;

    let state = thread.state();
    let code = match ending.code {
        // Only a session this client ended on purpose counts as a completed invocation.
        _ if on_purpose && !state.stalled => Some(0),
        Some(0) => Some(1),
        code => code,
    };
    let exit = ExitResult {
        code,
        terminated: ending.terminated,
        aborted: ending.aborted || (!on_purpose && ctx.is_ended()),
        timed_out: ending.timed_out || timed_out,
        overflow: ending.overflow || connection.violated(),
        stalled: state.stalled,
        ..ExitResult::default()
    };
    if exit.terminated {
        talked?;
    }
    Ok(Conversation {
        exit,
        text,
        usage: state.usage(),
        rate_limits: state.rate_limits.clone(),
        turns: state.turns,
        input_requested,
        reviewed,
    })
}

/// Ends the server after its session: its input is closed first, and its process group stopped if it does not exit. A
/// paused tree is stopped at once.
async fn shut_down(
    session: &dyn Session,
    mut end: JoinHandle<ExitResult>,
    ended: bool,
    paused: bool,
) -> ExitResult {
    if !ended {
        if !paused {
            session.end();
            if let Ok(exit) = timeout(GRACEFUL_EXIT, &mut end).await {
                return exit.unwrap_or_default();
            }
        }
        session.stop();
    }
    // An end nobody observed was not proven.
    end.await.unwrap_or_default()
}

/// The turn loop: this client's side of the conversation.
struct Talk<'a> {
    thread: &'a Arc<Thread>,
    connection: &'a Connection,
    session: &'a dyn Session,
    output_schema: Option<Value>,
    max_turns: i64,
    read_timeout: Duration,
    deadline: Instant,
    text: String,
    /// The deadline passed before the turn that was due.
    timed_out: bool,
    /// This client ends the session, rather than the server or its limits.
    on_purpose: bool,
    /// Every process of the session is stopped.
    paused: bool,
    input_requested: bool,
    reviewed: bool,
}

impl Talk<'_> {
    fn startup(&self) -> Duration {
        let left = self.deadline.saturating_duration_since(Instant::now());
        self.read_timeout.max(STARTUP_TIMEOUT).min(left).max(Duration::from_millis(1))
    }

    async fn run(&mut self, ctx: &Ctx, prompt: String, after_turn: &mut dyn AfterTurn) -> Result<()> {
        let initialized = self.connection.request("initialize", initialize(), self.startup()).await?;
        if !is_object(&initialized) {
            return Err(unavailable());
        }
        self.connection.notify("initialized");
        let started = self.connection.request("thread/start", thread_start(), self.startup()).await?;
        let id = text(started.member("thread").member("id")).ok_or_else(unavailable)?;
        self.thread.state().id = Some(id.clone());
        let mut input = prompt;
        for number in 1.. {
            if ctx.is_ended() || self.thread.state().ended {
                return Ok(());
            }
            if Instant::now() >= self.deadline {
                self.timed_out = true;
                return Ok(());
            }
            if !self.turn(ctx, &id, number, input).await? {
                return Ok(());
            }
            let last = number >= self.max_turns;
            let leader = self.session.pid();
            // Pausing does not end with the context: a tree half stopped must not be left behind.
            self.paused = match leader {
                Some(leader) => pause_tree(leader).await,
                None => true,
            };
            self.on_purpose = true;
            // Checks never run beside a session that could not be stopped; the caller checks after it ends.
            if !self.paused {
                return Ok(());
            }
            self.reviewed = true;
            let turn = Turn { number, text: self.text.clone(), last };
            let next = after_turn.after_turn(ctx, turn).await?;
            let Some(next) = next.filter(|_| !last) else { return Ok(()) };
            self.reviewed = false;
            self.on_purpose = false;
            if let Some(leader) = leader {
                resume_tree(leader);
            }
            self.paused = false;
            input = next;
        }
        Ok(())
    }

    /// Runs one turn and answers whether it completed.
    async fn turn(&mut self, ctx: &Ctx, thread: &str, number: i64, input: String) -> Result<bool> {
        self.thread.begin_turn(number);
        let mut params = obj! {
            "threadId" => thread,
            "input" => arr![obj! { "type" => "text", "text" => input, "text_elements" => arr![] }],
        };
        if let Some(schema) = &self.output_schema {
            params.set("outputSchema", schema);
        }
        let started = self.connection.request("turn/start", params, self.read_timeout).await?;
        let id = text(started.member("turn").member("id")).ok_or_else(unavailable)?;
        // The server's own notice of the start may have come first.
        self.thread.state().turn.id.get_or_insert(id);
        self.thread.settled(ctx).await;

        let (done, asked, id) = {
            let mut state = self.thread.state();
            state.end_wait();
            // A turn that completed is not stalled, even when a stall order came in the same instant.
            state.stalled &= !state.turn.done;
            (state.turn.done, state.turn.input_requested, state.turn.id.clone().unwrap_or_default())
        };
        if asked {
            if !done {
                let turn = obj! { "threadId" => thread, "turnId" => id };
                // The session ends whatever the server makes of it.
                let _ = self.connection.request("turn/interrupt", turn, self.read_timeout).await;
            }
            self.input_requested = true;
            self.on_purpose = true;
            return Ok(false);
        }
        let mut state = self.thread.state();
        if !done || !is(&state.turn.status, "completed") {
            return Ok(false);
        }
        self.text = state.turn.answer(&id);
        state.finished.insert(id);
        Ok(true)
    }
}

/// The thread as the server reports it, shared by the session's output and the turn loop.
struct Thread {
    watch: Option<Watch>,
    on_usage: Option<OnUsage>,
    now: Clock,
    state: Mutex<ThreadState>,
    /// Wakes the turn loop, which looks at the state again.
    woken: Notify,
}

#[derive(Default)]
struct ThreadState {
    /// The session's end was observed.
    ended: bool,
    /// None until the thread started.
    id: Option<String>,
    counted: Option<ThreadTokenTotals>,
    rate_limits: Option<RuntimeWorkResultRateLimits>,
    /// The turns started.
    turns: i64,
    stalled: bool,
    /// The turn in progress, or the last one.
    turn: TurnState,
    /// The turns that completed; what the server still says of them is ignored.
    finished: HashSet<String>,
    /// The turn's wait for output.
    wait: Option<Wait>,
}

struct TurnState {
    id: Option<String>,
    done: bool,
    status: Value,
    items: Value,
    input_requested: bool,
    messages: Vec<Message>,
}

struct Message {
    turn: String,
    text: String,
    is_final: bool,
}

impl Default for TurnState {
    /// No turn: nothing the server says belongs to it.
    fn default() -> TurnState {
        TurnState { done: true, ..TurnState::begun() }
    }
}

impl TurnState {
    fn begun() -> TurnState {
        TurnState {
            id: None,
            done: false,
            status: Value::Null,
            items: Value::Null,
            input_requested: false,
            messages: Vec::new(),
        }
    }

    /// The turn's final answer: its last final message, else its last message, else the text of the last agent message
    /// the completed turn listed.
    fn answer(&self, id: &str) -> String {
        let messages = || self.messages.iter().rev().filter(|message| message.turn == id);
        if let Some(message) = messages().find(|message| message.is_final).or_else(|| messages().next()) {
            return message.text.clone();
        }
        let items = self.items.as_array().unwrap_or_default();
        let listed = items.iter().rev().find(|item| is(item.member("type"), "agentMessage"));
        listed.and_then(|item| text(item.member("text"))).unwrap_or_default()
    }
}

impl ThreadState {
    /// Whether a message is of this thread; before the thread started, only one without a thread is.
    fn owns(&self, params: &Object) -> bool {
        match &self.id {
            Some(id) => params.string("threadId").is_some_and(|thread| thread.well_formed() == **id),
            None => !params.has("threadId"),
        }
    }

    fn usage(&self) -> Option<RuntimeWorkResultUsage> {
        self.counted.map(|counted| RuntimeWorkResultUsage {
            input_tokens: counted.input_tokens,
            output_tokens: counted.output_tokens,
            total_tokens: Some(counted.total_tokens),
            cached_input_tokens: counted.cached_input_tokens,
            turns: Some(self.turns),
        })
    }

    fn end_wait(&mut self) {
        if let Some(wait) = self.wait.take() {
            wait.end();
        }
    }
}

impl Thread {
    fn state(&self) -> MutexGuard<'_, ThreadState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report_usage(&self, state: &ThreadState) {
        if let Some(report) = &self.on_usage {
            report(state.usage().as_ref());
        }
    }

    fn begin_turn(self: &Arc<Self>, number: i64) {
        let mut state = self.state();
        state.turns = number;
        state.turn = TurnState::begun();
        self.report_usage(&state);
        if let Some(watch) = &self.watch {
            let thread = self.clone();
            state.wait = Some(watch.begin(move |_, _| thread.stall(number)));
        }
    }

    /// Ends the turn as stalled, unless it completed meanwhile.
    fn stall(&self, number: i64) {
        let mut state = self.state();
        if state.turns == number && !state.turn.done {
            state.stalled = true;
            self.woken.notify_one();
        }
    }

    /// Waits until the turn completed or asked for input, a stall was ordered, the session ended or the context did.
    async fn settled(&self, ctx: &Ctx) {
        loop {
            {
                let state = self.state();
                if state.turn.done || state.turn.input_requested || state.stalled || state.ended {
                    return;
                }
            }
            tokio::select! {
                () = self.woken.notified() => {}
                _ = ctx.done() => return,
            }
        }
    }
}

impl Peer for Thread {
    fn activity(&self) {
        let state = self.state();
        if let Some(watch) = &self.watch
            && !state.turn.done
        {
            watch.output();
        }
    }

    fn notification(&self, method: &str, params: &Object) {
        let mut state = self.state();
        match method {
            "thread/tokenUsage/updated" => {
                if state.owns(params)
                    && let Some(report) = ThreadTokenTotals::read(params.member("tokenUsage"))
                {
                    state.counted = Some(state.counted.map_or(report, |counted| counted.fold(report)));
                    self.report_usage(&state);
                }
                return;
            }
            "account/rateLimits/updated" => {
                let previous = state.rate_limits.take();
                state.rate_limits = merge_rate_limits(previous, params.member("rateLimits"), (self.now)());
                return;
            }
            _ => {}
        }
        if state.turn.done || !state.owns(params) {
            return;
        }
        let turn = params.member("turn");
        let Some(id) = text(params.member("turnId")).or_else(|| text(turn.member("id"))) else { return };
        if state.finished.contains(&id) || state.turn.id.as_ref().is_some_and(|current| *current != id) {
            return;
        }
        match method {
            "turn/started" => state.turn.id = Some(id),
            "item/completed" => {
                let item = params.member("item");
                if is(item.member("type"), "agentMessage")
                    && let Some(text) = text(item.member("text"))
                {
                    let is_final = is(item.member("phase"), "final_answer");
                    state.turn.messages.push(Message { turn: id, text, is_final });
                }
            }
            "turn/completed" => {
                state.turn.id = Some(id);
                state.turn.status = turn.member("status").clone();
                state.turn.items = turn.member("items").clone();
                state.turn.done = true;
                state.end_wait();
                self.woken.notify_one();
            }
            _ => {}
        }
    }

    /// Nothing is ever approved or answered for the agent: the turn that asked ends without it.
    fn request(&self, method: &str, params: &Object) -> Option<Object> {
        let refusal = match method {
            "item/tool/call" => {
                let text = obj! { "text" => "This tool is not available in this session.", "type" => "inputText" };
                return Some(obj! { "contentItems" => arr![text], "success" => false });
            }
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                obj! { "decision" => "cancel" }
            }
            "item/permissions/requestApproval" => obj! { "permissions" => Object::new(), "scope" => "turn" },
            "execCommandApproval" | "applyPatchApproval" => obj! { "decision" => "abort" },
            "item/tool/requestUserInput" => obj! { "answers" => Object::new() },
            "mcpServer/elicitation/request" => obj! { "action" => "cancel" },
            _ => return None,
        };
        let mut state = self.state();
        if !state.turn.done && state.owns(params) {
            state.turn.input_requested = true;
            self.woken.notify_one();
        }
        Some(refusal)
    }

    fn ended(&self) {
        self.state().ended = true;
        self.woken.notify_one();
    }
}

fn initialize() -> Object {
    let client = obj! { "name" => "milo-runner", "title" => Value::Null, "version" => "1" };
    obj! { "capabilities" => obj! { "experimentalApi" => false }, "clientInfo" => client }
}

fn thread_start() -> Object {
    obj! { "cwd" => "/workspace", "ephemeral" => true, "approvalPolicy" => "never" }
}

fn is_object(value: &Value) -> bool {
    matches!(value, Value::Object(_) | Value::Array(_))
}

/// The readiness proof of the app-server path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    /// How the session ended, without any output.
    pub exit: ExitResult,
    /// The step of the handshake that failed; None when the server initialized and started a thread.
    pub failed: Option<ProbeFailureStage>,
}

impl Probe {
    pub fn ready(&self) -> bool {
        self.failed.is_none()
    }
}

/// The probe reads no notification and supports no server request.
struct Prober;

impl Peer for Prober {}

/// Proves the app-server path in the given session: it initializes and starts an ephemeral thread, which needs no model
/// or network, and then ends the server. Each request waits at most `patience`. A session that cannot be started returns
/// the opener's error; every other failure is the probe's.
pub async fn probe_app_server(ctx: &Ctx, open: Opener<'_>, patience: Duration) -> Result<Probe> {
    let (connection, session, end) = Connection::open(ctx, open, Arc::new(Prober)).await?;
    let failed = match connection.request("initialize", initialize(), patience).await {
        Err(_) => Some(ProbeFailureStage::AppServerInitialize),
        Ok(initialized) => {
            connection.notify("initialized");
            let started = connection.request("thread/start", thread_start(), patience).await;
            let started = started.is_ok_and(|started| started.member("thread").member("id").as_js().is_some());
            (!is_object(&initialized) || !started).then_some(ProbeFailureStage::AppServerThread)
        }
    };
    let ended = end.is_finished();
    let exit = shut_down(&*session, end, ended, false).await;
    Ok(Probe { exit: ExitResult { stdout: String::new(), stderr: String::new(), ..exit }, failed })
}
