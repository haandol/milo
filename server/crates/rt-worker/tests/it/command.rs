//! The executable as a process, without the task that starts it.

use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream as StdStream;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;

use jsjson::obj;
use rt_process::pass;
use rustix::process::{Pid, Signal, kill_process};
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

use crate::SECOND;
use crate::task_side::TaskSide;

pub const WORKER: &str = env!("CARGO_BIN_EXE_runtime-worker");

fn worker() -> Command {
    let mut worker = Command::new(WORKER);
    worker.env_clear().stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).kill_on_drop(true);
    worker
}

/// Starts the worker with one end of a channel as its descriptor 3.
fn started() -> (Child, TaskSide) {
    let (task, channel) = StdStream::pair().unwrap();
    let mut worker = worker();
    pass(&mut worker, vec![channel.into()]);
    let child = worker.spawn().unwrap();
    task.set_nonblocking(true).unwrap();
    (child, TaskSide::new(UnixStream::from_std(task).unwrap()))
}

fn number(child: &Child) -> Pid {
    Pid::from_raw(child.id().expect("the worker runs") as i32).unwrap()
}

#[tokio::test]
async fn the_worker_fails_without_a_channel() {
    let without = |fd: Option<&str>| {
        let mut worker = worker();
        worker.envs(fd.map(|fd| ("NODE_CHANNEL_FD", fd)));
        worker
    };
    for fd in [None, Some("7"), Some("-1"), Some("three"), Some("")] {
        let status = without(fd).status().await.unwrap();
        assert_eq!(status.code(), Some(1), "{fd:?}");
    }
    let mut file = without(Some("3"));
    pass(&mut file, vec![OwnedFd::from(std::fs::File::open(WORKER).unwrap())]);
    assert_eq!(file.status().await.unwrap().code(), Some(1), "a file is no channel");
}

#[tokio::test]
async fn a_signal_stops_the_work_and_leaves_the_worker_to_answer() {
    let (mut worker, mut task) = started();
    task.expect("boot").await;
    kill_process(number(&worker), Signal::TERM).unwrap();
    kill_process(number(&worker), Signal::INT).unwrap();
    task.send(obj! { "type" => "launch" }).await;
    assert_eq!(task.fails("invalid_input").await, 0.0);
    assert!(task.next().await.is_none());
    let status = timeout(30 * SECOND, worker.wait()).await.unwrap().unwrap();
    assert_eq!(status.code(), Some(0));
}

#[tokio::test]
async fn a_second_signal_of_a_kind_ends_the_worker_by_its_default_effect() {
    let (mut worker, mut task) = started();
    task.expect("boot").await;
    let leader = number(&worker);
    let status = timeout(30 * SECOND, async {
        loop {
            // Signals that arrive before the first is handled count as one.
            let _ = kill_process(leader, Signal::TERM);
            if let Ok(Some(status)) = worker.try_wait() {
                return status;
            }
            sleep(SECOND / 100).await;
        }
    });
    assert_eq!(status.await.unwrap().signal(), Some(Signal::TERM.as_raw()));
}
