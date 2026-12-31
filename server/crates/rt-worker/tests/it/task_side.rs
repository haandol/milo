//! The task's end of a worker's channel, held by the test.

use ctx::Ctx;
use jsjson::{Object, Value, obj};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::SECOND;

/// The task's end of the channel.
pub struct TaskSide {
    channel: BufReader<UnixStream>,
}

impl TaskSide {
    pub fn new(channel: UnixStream) -> TaskSide {
        TaskSide { channel: BufReader::new(channel) }
    }

    pub async fn send_line(&mut self, line: &str) {
        self.channel.write_all(format!("{line}\n").as_bytes()).await.unwrap();
    }

    pub async fn send(&mut self, message: Object) {
        self.send_line(&message.to_json()).await;
    }

    /// The worker's next message; None once it closed the channel.
    pub async fn next(&mut self) -> Option<Object> {
        let mut line = String::new();
        let read = timeout(60 * SECOND, self.channel.read_line(&mut line)).await.expect("the worker says more");
        if read.unwrap() == 0 {
            return None;
        }
        match jsjson::parse(&line) {
            Ok(Value::Object(message)) => Some(message),
            other => panic!("no message: {other:?}"),
        }
    }

    /// The worker's next message, which is of this type.
    pub async fn expect(&mut self, kind: &str) -> Object {
        let message = self.next().await.unwrap_or_else(|| panic!("the channel ended before {kind}"));
        assert_eq!(message.text("type"), kind, "{message:?}");
        message
    }

    /// Launches the worker once it booted.
    pub async fn launch(&mut self, launch: Object) {
        self.expect("boot").await;
        self.send(launch.with("type", "launch")).await;
    }

    /// Waits for a message that completes without a result and with this error, and answers how long the work ran.
    pub async fn fails(&mut self, error: &str) -> f64 {
        let completed = self.expect("completed").await;
        let outcome = completed.object("outcome").unwrap();
        assert_eq!(outcome.member("result"), &Value::Null);
        assert_eq!(outcome.text("error"), error);
        assert_eq!(outcome.bool("terminated"), Some(true));
        outcome.number("activeMs").unwrap()
    }
}

/// A worker that runs in this process.
pub struct Served {
    pub task: TaskSide,
    worker: JoinHandle<()>,
}

impl Served {
    /// Starts one under `ctx`, which a termination signal ends.
    pub fn start(ctx: Ctx) -> Served {
        let (task, channel) = UnixStream::pair().unwrap();
        let worker = tokio::spawn(async move { rt_worker::serve(&ctx, channel).await });
        Served { task: TaskSide::new(task), worker }
    }

    /// Starts one and launches it.
    pub async fn launched(launch: Object) -> Served {
        let mut served = Served::start(Ctx::background());
        served.task.launch(launch).await;
        served
    }

    /// Checks that the worker said nothing more, closed the channel and is done.
    pub async fn ended(mut self) {
        assert_eq!(self.task.next().await.map(|message| message.to_json()), None);
        timeout(30 * SECOND, self.worker).await.expect("the worker is done").unwrap();
    }

    /// Closes the task's end of the channel and waits until the worker is done.
    pub async fn disconnected(self) {
        drop(self.task);
        timeout(30 * SECOND, self.worker).await.expect("the worker is done without its channel").unwrap();
    }
}

#[tokio::test]
async fn a_channel_that_ends_before_the_launch_ends_the_worker() {
    let mut served = Served::start(Ctx::background());
    served.task.expect("boot").await;
    served.disconnected().await;
}

#[tokio::test]
async fn a_launch_outside_the_contract_is_invalid_input() {
    let sandbox =
        || obj! { "codexExecutable" => "/bin/false", "adrWriterPath" => "/x", "ontologyWriterPath" => "/x" };
    let check = obj! { "kind" => "check", "remainingMs" => 60_000 };
    for (case, launch) in [
        ("an incomplete input", obj! { "input" => check, "model" => "m", "sandbox" => sandbox() }),
        ("no input", obj! { "model" => "m", "sandbox" => sandbox() }),
        ("no sandbox", obj! { "input" => Value::Null, "model" => "m" }),
        ("a sandbox that is none", obj! { "input" => Value::Null, "model" => "m", "sandbox" => "x" }),
    ] {
        let mut served = Served::launched(launch).await;
        assert_eq!(served.task.fails("invalid_input").await, 0.0, "{case}");
        served.ended().await;
    }
}
