//! One worker process from its start to its proven end.

use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::time::Duration;

use base::{Result, ResultExt, err};
use rt_process::{Pid, command_environment, own_session, pass, terminate_group};
use rustix::process::{Signal, kill_process_group};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::channel::{CHANNEL_FD, CHANNEL_VARIABLE, Channel, Orders, SERIALIZATION_VARIABLE};
use crate::{InvalidMessage, Message, Order};

/// How long the task waits for a worker's group to disappear.
const GROUP_TIMEOUT: Duration = Duration::from_secs(5);

/// A started worker process and its channel. Dropping it disconnects the channel and kills the worker's group unless
/// that was done or the worker ended; the process is still reaped once it exits.
pub(crate) struct Worker {
    leader: Pid,
    /// The worker's group may still have to be killed. Its number may be another's once it ended.
    alive: bool,
    channel: Channel,
    /// Tells `end` that the channel ended; None once it was told.
    channel_end: Option<oneshot::Sender<()>>,
    /// Whether the worker exited with 0 and its whole group is gone, once it exited and its channel ended.
    end: JoinHandle<bool>,
}

/// What a worker did.
pub(crate) enum Event {
    Message(Result<Message, InvalidMessage>),
    /// A required order could not reach the worker.
    Lost,
    /// The worker exited and its channel ended: whether it exited normally and its whole group is confirmed gone.
    Ended(bool),
}

impl Worker {
    /// Starts the worker in its own session, with no standard streams and the channel as its only other descriptor. It is
    /// called inside a Tokio runtime.
    pub fn start(command: &[String]) -> Result<Worker> {
        let (program, args) = command.split_first().ok_or_else(|| err!("no runtime worker"))?;
        let (task, worker) = UnixStream::pair().context("worker channel")?;
        let channel = Channel::new(task).context("worker channel")?;
        let mut command = Command::new(program);
        command.args(args).env_clear().envs(environment());
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        own_session(&mut command);
        pass(&mut command, vec![worker.into()]);
        let child = command.spawn().context("start worker")?;
        // Only the worker holds its end of the channel now, so the channel ends with it.
        drop(command);
        let leader =
            child.id().and_then(|id| Pid::from_raw(id as i32)).expect("a child not waited for has a number");
        let (channel_end, ended) = oneshot::channel();
        let end = tokio::spawn(end(child, leader, ended));
        Ok(Worker { leader, alive: true, channel, channel_end: Some(channel_end), end })
    }

    pub fn orders(&self) -> &Orders {
        &self.channel.orders
    }

    pub fn send(&self, order: &Order) {
        self.channel.orders.send(order);
    }

    /// Waits for what the worker does next, until it ended. The wait may be given up and begun again.
    pub async fn next(&mut self) -> Event {
        loop {
            tokio::select! {
                biased;
                Some(()) = self.channel.lost.recv() => return Event::Lost,
                normal = &mut self.end => {
                    self.alive = false;
                    return Event::Ended(normal.unwrap_or(false));
                }
                message = self.channel.messages.recv(), if self.channel_end.is_some() => {
                    if let Some(message) = message {
                        return Event::Message(message);
                    }
                    if let Some(channel_end) = self.channel_end.take() {
                        // Only the runtime's own end takes away the task that hears it.
                        let _ = channel_end.send(());
                    }
                }
            }
        }
    }

    /// Kills the worker's whole group, once.
    pub fn kill(&mut self) {
        if std::mem::take(&mut self.alive) {
            // A group that ended meanwhile needs no kill.
            let _ = kill_process_group(self.leader, Signal::KILL);
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.kill();
    }
}

/// The worker's whole environment: the command environment and the channel's description.
fn environment() -> BTreeMap<String, String> {
    let mut environment = command_environment();
    environment.insert(CHANNEL_VARIABLE.to_owned(), CHANNEL_FD.to_string());
    environment.insert(SERIALIZATION_VARIABLE.to_owned(), "json".to_owned());
    environment
}

/// Reaps the worker once it exits, and once its channel ended too, sees to the end of its whole group. Answers whether
/// it exited with 0 and the group is gone; never so when the worker was dropped before.
async fn end(mut child: Child, leader: Pid, channel_end: oneshot::Receiver<()>) -> bool {
    let status = child.wait().await;
    // A process a signal ended has no exit code.
    let normal = status.is_ok_and(|status| status.code() == Some(0));
    channel_end.await.is_ok() && terminate_group(leader, GROUP_TIMEOUT).await && normal
}
