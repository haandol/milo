//! The protocol's rules, against a server in this process.

use std::future::ready;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base::Error;
use cruntime::RuntimeError;
use ctx::Ctx;
use jsjson::{Object, Value, arr, obj};
use rt_codex::appserver::{AfterTurn, Conversation, Opener, Options, Session, Turn, converse, probe_app_server};
use rt_process::watch::Watch;
use rt_process::{ExitResult, Pid, RuntimeFailure};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::After;

const SECOND: Duration = Duration::from_secs(1);

/// What a server does with a message it received: the lines it writes, and [`GONE`] when it ends.
type Script = Box<dyn FnMut(&Object) -> Vec<String> + Send>;

const GONE: &str = "gone";

/// What the client did to the session.
#[derive(Clone, Default)]
struct Trace(Arc<Mutex<Vec<String>>>);

impl Trace {
    fn add(&self, line: &str) {
        self.0.lock().unwrap().push(line.to_owned());
    }

    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    /// The messages the client wrote that hold this text.
    fn with(&self, text: &str) -> Vec<String> {
        self.lines().into_iter().filter(|line| line.contains(text)).collect()
    }
}

/// A server without a process. It ends with its input unless it ignores that.
struct Double {
    trace: Trace,
    input: mpsc::UnboundedSender<String>,
    exit: Arc<watch::Sender<Option<ExitResult>>>,
    /// How it ends when its input does.
    at_end: Option<ExitResult>,
    /// How it ends when it is stopped or leaves on its own.
    at_stop: ExitResult,
}

#[async_trait::async_trait]
impl Session for Double {
    fn pid(&self) -> Option<Pid> {
        None
    }

    fn write(&self, data: String) -> bool {
        self.trace.add(data.strip_suffix('\n').expect("a message ends its line"));
        self.input.send(data).is_ok()
    }

    fn end(&self) {
        self.trace.add("end");
        if let Some(exit) = &self.at_end {
            self.exit.send_replace(Some(exit.clone()));
        }
    }

    fn stop(&self) {
        self.trace.add("stop");
        self.exit.send_replace(Some(self.at_stop.clone()));
    }

    async fn wait(&self) -> ExitResult {
        self.exit.subscribe().wait_for(Option::is_some).await.unwrap().clone().unwrap()
    }
}

fn exited() -> ExitResult {
    ExitResult { code: Some(0), terminated: true, ..ExitResult::default() }
}

fn killed() -> ExitResult {
    ExitResult { terminated: true, ..ExitResult::default() }
}

/// Opens a server that follows the script and ends so with its input, or when it is stopped.
fn open<'a>(trace: &Trace, at_end: Option<ExitResult>, at_stop: ExitResult, mut script: Script) -> Opener<'a> {
    let trace = trace.clone();
    Box::new(move |_, mut on_stdout| {
        let (input, mut messages) = mpsc::unbounded_channel::<String>();
        let exit = Arc::new(watch::channel(None).0);
        let (leave, left) = (exit.clone(), at_stop.clone());
        tokio::spawn(async move {
            while let Some(message) = messages.recv().await {
                let Ok(Value::Object(message)) = jsjson::parse(&message) else { panic!("{message}") };
                for line in script(&message) {
                    if line == GONE {
                        leave.send_replace(Some(left.clone()));
                        return;
                    }
                    // A message arrives in whatever pieces the pipe makes of it.
                    let (start, end) = line.as_bytes().split_at(line.len() / 2);
                    on_stdout(start);
                    on_stdout(&[end, b"\n"].concat());
                }
            }
        });
        let session: Arc<dyn Session> = Arc::new(Double { trace, input, exit, at_end, at_stop });
        Box::pin(ready(Ok(session)))
    })
}

/// A server that starts the thread and then writes these lines, once, when its first turn starts.
fn turn_of(lines: impl IntoIterator<Item = Object>) -> Script {
    let mut lines: Vec<_> = lines.into_iter().map(|line| line.to_json()).collect();
    Box::new(move |message| {
        let result = match message.text("method").as_str() {
            "initialize" | "turn/interrupt" => Object::new(),
            "thread/start" => obj! { "thread" => obj! { "id" => "thread-1" } },
            "turn/start" => obj! { "turn" => obj! { "id" => "turn-1" } },
            _ => return Vec::new(),
        };
        let mut said = vec![obj! { "id" => message.member("id"), "result" => result }.to_json()];
        if message.text("method") == "turn/start" {
            said.append(&mut lines);
        }
        said
    })
}

fn notice(method: &str, params: Object) -> Object {
    obj! { "method" => method, "params" => obj! { "threadId" => "thread-1" }.into_iter().chain(params).collect::<Object>() }
}

fn completed() -> Object {
    notice("turn/completed", obj! { "turn" => obj! { "id" => "turn-1", "status" => "completed" } })
}

fn message(turn: &str, text: &str, phase: &str) -> Object {
    let item = obj! { "type" => "agentMessage", "text" => text, "phase" => phase };
    notice("item/completed", obj! { "turnId" => turn, "item" => item })
}

fn options<'a>(open: Opener<'a>, after_turn: &'a mut dyn AfterTurn) -> Options<'a> {
    Options {
        open,
        prompt: "prompt".to_owned(),
        output_schema: None,
        max_turns: 1,
        watch: None,
        read_timeout: 5 * SECOND,
        deadline: Instant::now() + 3600 * SECOND,
        after_turn,
        on_usage: None,
        now: None,
    }
}

/// Holds one turn with a server that writes these lines after it started it.
async fn hold(lines: impl IntoIterator<Item = Object>) -> (Conversation, Trace) {
    let trace = Trace::default();
    let mut after = After(|_| ready(Ok(None)));
    let open = open(&trace, Some(exited()), killed(), turn_of(lines));
    let conversation = converse(&Ctx::background(), options(open, &mut after)).await.unwrap();
    (conversation, trace)
}

#[tokio::test(start_paused = true)]
async fn the_client_writes_exactly_these_messages() {
    let (conversation, trace) = hold([completed()]).await;
    assert_eq!(conversation.exit, exited());
    let client = r#"{"capabilities":{"experimentalApi":false},"clientInfo":{"name":"milo-runner","title":null,"version":"1"}}"#;
    let thread = r#"{"cwd":"/workspace","ephemeral":true,"approvalPolicy":"never"}"#;
    let turn = r#"{"threadId":"thread-1","input":[{"type":"text","text":"prompt","text_elements":[]}]}"#;
    let messages = [
        format!(r#"{{"id":1,"method":"initialize","params":{client}}}"#),
        r#"{"method":"initialized"}"#.to_owned(),
        format!(r#"{{"id":2,"method":"thread/start","params":{thread}}}"#),
        format!(r#"{{"id":3,"method":"turn/start","params":{turn}}}"#),
    ];
    assert_eq!(trace.lines()[..4], messages);
    // The session stayed stopped while the checks ran, so it is not asked to end on its own.
    assert_eq!(trace.lines()[4..], ["stop"]);
}

#[tokio::test(start_paused = true)]
async fn each_server_request_is_refused_in_its_own_terms_and_answered_under_its_own_id() {
    let tool = r#""result":{"contentItems":[{"text":"This tool is not available in this session.","type":"inputText"}],"success":false}"#;
    let cancel = r#""result":{"decision":"cancel"}"#;
    let abort = r#""result":{"decision":"abort"}"#;
    for (method, answer, asks) in [
        ("item/tool/call", tool, false),
        ("item/commandExecution/requestApproval", cancel, true),
        ("item/fileChange/requestApproval", cancel, true),
        ("item/permissions/requestApproval", r#""result":{"permissions":{},"scope":"turn"}"#, true),
        ("execCommandApproval", abort, true),
        ("applyPatchApproval", abort, true),
        ("item/tool/requestUserInput", r#""result":{"answers":{}}"#, true),
        ("mcpServer/elicitation/request", r#""result":{"action":"cancel"}"#, true),
        ("thread/unknown", r#""error":{"code":-32601,"message":"Method not supported."}"#, false),
    ] {
        let request = notice(method, Object::new()).with("id", "request-1");
        // A turn that asked for nothing goes on to its end.
        let rest = (!asks).then(completed);
        let (conversation, trace) = hold(std::iter::once(request).chain(rest)).await;
        assert_eq!(trace.with("request-1"), [format!(r#"{{"id":"request-1",{answer}}}"#)], "{method}");
        assert_eq!((conversation.input_requested, conversation.reviewed), (asks, !asks), "{method}");
        assert_eq!(trace.with("turn/interrupt").len(), usize::from(asks), "{method}");
        assert_eq!(conversation.exit, exited(), "{method}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_s_id_is_written_back_as_it_was_read() {
    let ids = ["7", "1.5", r#""a\ud800""#, "0"];
    let requests = ids.map(|id| obj! { "method" => "unknown", "id" => jsjson::parse(id).unwrap() });
    // Without a text or number for an id it is a notification.
    let rest = [obj! { "method" => "unknown", "id" => Value::Null }, completed()];
    let (_, trace) = hold(requests.into_iter().chain(rest)).await;
    let answered = trace.with("not supported");
    assert_eq!(
        answered,
        ids.map(|id| format!(r#"{{"id":{id},"error":{{"code":-32601,"message":"Method not supported."}}}}"#))
    );
}

#[tokio::test(start_paused = true)]
async fn an_approval_of_another_thread_does_not_end_the_turn() {
    let request = obj! {
        "id" => 1, "method" => "execCommandApproval", "params" => obj! { "threadId" => "thread-2" },
    };
    let (conversation, trace) = hold([request, completed()]).await;
    assert!(!conversation.input_requested && conversation.reviewed);
    assert_eq!(trace.with("abort").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn what_the_server_says_of_another_thread_or_turn_is_ignored() {
    let usage = |thread: &str, count: i64| {
        let total = obj! { "inputTokens" => count, "outputTokens" => count, "totalTokens" => count };
        let params = obj! { "threadId" => thread, "tokenUsage" => obj! { "total" => total } };
        obj! { "method" => "thread/tokenUsage/updated", "params" => params }
    };
    let other = obj! { "id" => "turn-9", "status" => "completed" };
    let foreign = obj! { "threadId" => "thread-2", "turn" => obj! { "id" => "turn-1", "status" => "failed" } };
    let (conversation, _) = hold([
        notice("turn/started", obj! { "turn" => obj! { "id" => "turn-1" } }),
        usage("thread-2", 90),
        usage("thread-1", 10),
        notice("turn/completed", obj! { "turn" => other }),
        obj! { "method" => "turn/completed", "params" => foreign },
        message("turn-1", "mine", ""),
        message("turn-9", "another turn's", "final_answer"),
        completed(),
        // The turn is over: nothing changes its answer.
        message("turn-1", "late", "final_answer"),
    ])
    .await;
    assert_eq!(conversation.text, "mine");
    assert_eq!(conversation.usage.map(|usage| usage.input_tokens), Some(10));
    assert_eq!(conversation.exit.code, Some(0));
}

#[tokio::test(start_paused = true)]
async fn the_answer_is_the_last_final_message_else_the_last_message_else_the_one_the_turn_lists() {
    let listed = || {
        let items = arr![
            obj! { "type" => "agentMessage", "text" => "listed first" },
            obj! { "type" => "agentMessage", "text" => "listed last" },
            obj! { "type" => "reasoning", "text" => "private" },
        ];
        let turn = obj! { "id" => "turn-1", "status" => "completed", "items" => items };
        notice("turn/completed", obj! { "turn" => turn })
    };
    let reasoning = || {
        let item = obj! { "type" => "reasoning", "text" => "private" };
        notice("item/completed", obj! { "turnId" => "turn-1", "item" => item })
    };
    let said = |text, phase| message("turn-1", text, phase);
    for (messages, answer) in [
        (vec![said("one", "final_answer"), said("two", "final_answer"), said("three", "comment")], "two"),
        (vec![said("one", "comment"), said("two", ""), reasoning()], "two"),
        (vec![reasoning()], "listed last"),
    ] {
        let (conversation, _) = hold(messages.into_iter().chain([listed()])).await;
        assert_eq!(conversation.text, answer);
    }
    assert_eq!(hold([completed()]).await.0.text, "");
}

#[tokio::test(start_paused = true)]
async fn a_turn_that_did_not_complete_ends_the_session_unreviewed() {
    let failed = obj! { "turn" => obj! { "id" => "turn-1", "status" => "failed" } };
    let (conversation, trace) = hold([message("turn-1", "partial", ""), notice("turn/completed", failed)]).await;
    // The server ended well, but this client did not end it on purpose.
    assert_eq!(conversation.exit, ExitResult { code: Some(1), ..exited() });
    assert_eq!((&*conversation.text, conversation.reviewed, conversation.turns), ("", false, 1));
    assert_eq!(trace.lines().last().unwrap(), "end");
}

#[tokio::test(start_paused = true)]
async fn malformed_and_unexpected_lines_are_ignored() {
    let trace = Trace::default();
    let mut server = turn_of([message("turn-1", "answer", ""), completed()]);
    let noisy: Script = Box::new(move |message| {
        let noise = ["", "not json", "null", "[1]", r#"{"id":99,"result":{}}"#, r#"{"id":1.5,"result":{}}"#, "{}"];
        let noise = noise.into_iter().map(str::to_owned);
        noise.chain(server(message)).collect()
    });
    let mut after = After(|_| ready(Ok(None)));
    let options = options(open(&trace, Some(exited()), killed(), noisy), &mut after);
    assert_eq!(converse(&Ctx::background(), options).await.unwrap().text, "answer");
}

/// A server that answers nothing from this method on.
fn silent_from(method: &'static str) -> Script {
    let mut server = turn_of([]);
    let mut silent = false;
    Box::new(move |message| {
        silent |= message.text("method") == method;
        if silent { Vec::new() } else { server(message) }
    })
}

#[tokio::test(start_paused = true)]
async fn the_handshake_waits_thirty_seconds_within_the_deadline_and_a_turn_the_response_wait() {
    for (silent, deadline, waited) in [
        ("initialize", 3600, 30 * SECOND),
        ("thread/start", 3600, 30 * SECOND),
        ("initialize", 12, 12 * SECOND),
        ("initialize", 0, Duration::from_millis(1)),
        ("turn/start", 3600, 5 * SECOND),
    ] {
        let trace = Trace::default();
        let mut after = After(|_| ready(Ok(None)));
        let start = Instant::now();
        let options = Options {
            deadline: start + deadline * SECOND,
            ..options(open(&trace, Some(exited()), killed(), silent_from(silent)), &mut after)
        };
        let result = converse(&Ctx::background(), options).await;
        assert_eq!(start.elapsed(), waited, "{silent} within {deadline} s");
        // A wait the deadline cut short is the end of the conversation's time, not a failure of the server.
        if waited < deadline * SECOND {
            let error = result.unwrap_err();
            assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::ToolUnavailable), "{silent}");
        } else {
            assert!(result.unwrap().exit.timed_out, "{silent} within {deadline} s");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn what_the_server_says_of_an_error_never_leaves_the_runtime() {
    for answer in [
        obj! { "error" => obj! { "code" => 1, "message" => "TEST-SECRET-0f3a9c" } },
        obj! { "error" => Value::Null, "result" => obj! { "turn" => obj! { "id" => "TEST-SECRET-0f3a9c" } } },
        obj! { "result" => obj! { "turn" => obj! { "id" => 5, "note" => "TEST-SECRET-0f3a9c" } } },
        Object::new(),
    ] {
        let trace = Trace::default();
        let mut server = turn_of([]);
        let failing: Script = Box::new(move |message| match message.text("method").as_str() {
            "turn/start" => vec![answer.clone().with("id", message.member("id")).to_json()],
            _ => server(message),
        });
        let mut after = After(|_| ready(Ok(None)));
        let options = options(open(&trace, Some(exited()), killed(), failing), &mut after);
        let error = converse(&Ctx::background(), options).await.unwrap_err();
        assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::ToolUnavailable));
        assert!(!format!("{error} {error:?}").contains("SECRET"));
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_does_not_end_with_its_input_is_stopped_after_two_seconds() {
    let trace = Trace::default();
    let start = Instant::now();
    let open = open(&trace, None, killed(), turn_of([]));
    let probe = probe_app_server(&Ctx::background(), open, 45 * SECOND).await.unwrap();
    assert!(probe.ready(), "{probe:?}");
    assert_eq!(probe.exit, killed());
    assert_eq!(trace.lines()[3..], ["end", "stop"]);
    assert_eq!(start.elapsed(), 2 * SECOND);
}

/// Without a proof of the session's end no outcome of the work is known, whatever failed in it.
#[tokio::test(start_paused = true)]
async fn an_unproven_end_is_returned_rather_than_the_error_before_it() {
    for (at_stop, failed) in [(killed(), true), (ExitResult::default(), false)] {
        let trace = Trace::default();
        let mut after = After(|_| ready(Err(Error::from(RuntimeFailure(RuntimeError::InvalidInput)))));
        let options = options(open(&trace, None, at_stop, turn_of([completed()])), &mut after);
        let result = converse(&Ctx::background(), options).await;
        assert_eq!(result.is_err(), failed);
        if let Ok(conversation) = result {
            assert!(!conversation.exit.terminated && conversation.reviewed, "{conversation:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_ends_on_its_own_ends_the_conversation_without_success() {
    // Ending well in the middle of a turn is no success either.
    for (code, seen) in [(Some(7), Some(7)), (Some(0), Some(1)), (None, None)] {
        for method in ["turn/start", "thread/start"] {
            let trace = Trace::default();
            let mut server = turn_of([]);
            let leaving: Script = Box::new(move |message| {
                let leaves = message.text("method") == method;
                // Within a turn it leaves once the turn started, else before it answers.
                let said = if leaves && method == "thread/start" { Vec::new() } else { server(message) };
                said.into_iter().chain(leaves.then(|| GONE.to_owned())).collect()
            });
            let mut after = After(|_| ready(Ok(None)));
            let lost = ExitResult { code, ..killed() };
            let options = options(open(&trace, None, lost, leaving), &mut after);
            let start = Instant::now();
            match converse(&Ctx::background(), options).await {
                Ok(conversation) => {
                    assert_eq!(method, "turn/start");
                    assert_eq!(conversation.exit, ExitResult { code: seen, ..killed() });
                    assert_eq!((conversation.turns, conversation.reviewed), (1, false));
                }
                Err(error) => {
                    assert_eq!(method, "thread/start");
                    assert_eq!(RuntimeFailure::code_of(&error), Some(RuntimeError::ToolUnavailable));
                }
            }
            assert_eq!(start.elapsed(), Duration::ZERO, "nothing waits for a server that is gone");
            assert!(!trace.lines().iter().any(|line| line == "end" || line == "stop"));
        }
    }
}

/// A stall ordered in the instant the turn completed does not undo the turn.
#[tokio::test(start_paused = true)]
async fn a_completed_turn_is_not_stalled() {
    let trace = Trace::default();
    let watch = Watch::default();
    let order = watch.clone();
    let mut server = turn_of([]);
    let racing: Script = Box::new(move |message| {
        let said = server(message);
        if message.text("method") != "turn/start" {
            return said;
        }
        assert!(order.stall(Duration::ZERO), "the turn is watched once it is asked for");
        said.into_iter().chain([completed().to_json()]).collect()
    });
    let mut reviewed: Option<Turn> = None;
    let mut after = After(|turn| {
        reviewed = Some(turn);
        ready(Ok(None))
    });
    let options =
        Options { watch: Some(watch), ..options(open(&trace, Some(exited()), exited(), racing), &mut after) };
    let conversation = converse(&Ctx::background(), options).await.unwrap();
    assert_eq!(conversation.exit, exited());
    assert_eq!(reviewed, Some(Turn { number: 1, text: String::new(), last: true }));
}
