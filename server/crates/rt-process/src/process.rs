//! One child process from its start to its proven end.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::future::pending;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use base::{Result, err};
use cruntime::RuntimeError;
use ctx::Ctx;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::{Child, Command};
use tokio::sync::{Notify, mpsc, watch as signal};
use tokio::time::sleep;

use crate::descriptors::end_with_owner;
use crate::watch::{Wait, Watch};
use crate::{RuntimeFailure, own_session, pass, terminate_group};

/// The most a stopped process has to end: the grace a stopped execution has.
pub const TERMINATION_GRACE: Duration = Duration::from_millis(domain::TERMINATION_GRACE_MS as u64);

/// The bound on the output a process may write when its options set none.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

/// Receives standard output as it arrives. It bounds what it keeps, returns promptly and does not panic.
pub type OnStdout = Box<dyn FnMut(&[u8]) + Send>;

/// The limits and plumbing of one process.
#[derive(Default)]
pub struct Options {
    /// The working directory; None is the caller's.
    pub dir: Option<PathBuf>,
    /// The process's deadline; a process without one is refused as `budget_exhausted`.
    pub timeout: Duration,
    /// Tells how long the process has written nothing, for the conductor step to judge a stall by; a stall it orders
    /// stops the process as stalled. The process itself is never timed for a stall.
    pub watch: Option<Watch>,
    /// Adds to, or overrides, [`command_environment`].
    pub env: BTreeMap<String, String>,
    /// Bounds the standard output and error collected together; None is [`DEFAULT_MAX_OUTPUT_BYTES`]. Output passed to
    /// `on_stdout` or discarded does not count.
    pub max_output_bytes: Option<usize>,
    /// The window a stopped process has to end, between a millisecond and [`TERMINATION_GRACE`], which None is.
    pub termination: Option<Duration>,
    /// Receives standard output instead of its being collected. It is never called once the result settled.
    pub on_stdout: Option<OnStdout>,
    /// Discards standard error instead of collecting it. Discarded output still counts as activity for the watch.
    pub discard_stderr: bool,
    /// What [`run`] writes to the process's input before it closes it.
    pub input: String,
    /// The child's descriptors 3, 4, … in order. This process's copies are closed once the child started, and on every
    /// path that fails before.
    pub extra_files: Vec<OwnedFd>,
}

/// How a process ended and what it wrote. The default is an end that was not proven.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ExitResult {
    /// The exit code; None when a signal ended the process or its end was never observed.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// The process and its whole group are confirmed gone.
    pub terminated: bool,
    /// The process reached its deadline and was stopped.
    pub timed_out: bool,
    /// The caller's context ended and the process was stopped.
    pub aborted: bool,
    /// The collected output passed its bound and the process was stopped.
    pub overflow: bool,
    /// The conductor step judged the process stalled, as it wrote nothing for the stall time, and it was stopped.
    pub stalled: bool,
}

impl fmt::Debug for ExitResult {
    /// States how much the process wrote, never what: its output may hold a secret.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExitResult")
            .field("code", &self.code)
            .field("stdout_bytes", &self.stdout.len())
            .field("stderr_bytes", &self.stderr.len())
            .field("terminated", &self.terminated)
            .field("timed_out", &self.timed_out)
            .field("aborted", &self.aborted)
            .field("overflow", &self.overflow)
            .field("stalled", &self.stalled)
            .finish()
    }
}

/// The whole environment a child starts from: it inherits no user, cloud, model, loader, proxy or credential
/// variable.
pub fn command_environment() -> BTreeMap<String, String> {
    [("PATH", "/usr/local/bin:/usr/bin:/bin"), ("LANG", "C.UTF-8"), ("LC_ALL", "C.UTF-8")]
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .into()
}

/// Starts a process, writes `options.input` to it, closes its input and waits for its result.
pub async fn run<A: AsRef<OsStr>>(
    ctx: &Ctx,
    command: impl AsRef<OsStr>,
    args: impl IntoIterator<Item = A>,
    mut options: Options,
) -> Result<ExitResult> {
    let input = std::mem::take(&mut options.input);
    let handle = start(ctx, command, args, options)?;
    handle.write(input);
    handle.end();
    Ok(handle.wait().await)
}

/// Starts a process under the same ownership, deadline, output and termination rules as [`run`], keeping its input open
/// for a long-lived protocol peer. It refuses a process whose context already ended (`cancelled`) or that has no
/// timeout (`budget_exhausted`), and reports one that cannot be started as `tool_unavailable`. It is called inside a
/// Tokio runtime.
pub fn start<A: AsRef<OsStr>>(
    ctx: &Ctx,
    command: impl AsRef<OsStr>,
    args: impl IntoIterator<Item = A>,
    options: Options,
) -> Result<Handle> {
    const UNAVAILABLE: RuntimeFailure = RuntimeFailure(RuntimeError::ToolUnavailable);
    if let Some(ended) = ctx.ended() {
        return Err(RuntimeFailure(RuntimeError::Cancelled).caused_by(ended));
    }
    if options.timeout.is_zero() {
        return Err(RuntimeFailure(RuntimeError::BudgetExhausted).into());
    }
    let name = command.as_ref();
    let mut environment = command_environment();
    environment.extend(options.env);
    let program = look_up(name, &environment["PATH"], options.dir.as_deref())
        .ok_or_else(|| UNAVAILABLE.caused_by(err!("no such command on the child's PATH")))?;

    let mut command = Command::new(program);
    command.arg0(name).args(args).env_clear().envs(environment);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = &options.dir {
        command.current_dir(dir);
    }
    own_session(&mut command);
    end_with_owner(&mut command);
    pass(&mut command, options.extra_files);
    let child = command.spawn().map_err(|error| UNAVAILABLE.caused_by(error))?;
    // A started child holds its own copies of the files it was passed.
    drop(command);
    let leader = child.id().and_then(|id| Pid::from_raw(id as i32)).expect("a child not waited for has a number");

    let orders = Arc::new(Orders::default());
    let wait = options.watch.as_ref().map(|watch| {
        let orders = orders.clone();
        watch.begin(move |wait, _| {
            orders.stalled.store(true, Ordering::Release);
            // The wait ends at once, so the quiet time stops growing while the process is stopped.
            wait.end();
            orders.stop.notify_one();
        })
    });
    let (input, queue) = mpsc::unbounded_channel();
    let (settle, settled) = signal::channel(None);
    let owner = Owner {
        ctx: ctx.clone(),
        group: Group { leader, owned: true },
        child,
        orders: orders.clone(),
        timeout: options.timeout,
        termination: options
            .termination
            .unwrap_or(TERMINATION_GRACE)
            .clamp(Duration::from_millis(1), TERMINATION_GRACE),
        watch: options.watch,
        wait,
        on_stdout: options.on_stdout,
        discard_stderr: options.discard_stderr,
        max_output_bytes: options.max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES),
    };
    tokio::spawn(owner.run(queue, settle));
    Ok(Handle { leader, input: Mutex::new(Some(input)), orders, settled })
}

/// Finds a command as the child's own PATH resolves it; a name with a slash is taken as it is, relative to the working
/// directory.
fn look_up(command: &OsStr, path: &str, dir: Option<&Path>) -> Option<OsString> {
    if command.as_bytes().contains(&b'/') {
        return Some(command.to_owned());
    }
    if command.is_empty() || path.is_empty() {
        return None;
    }
    path.split(':').find_map(|directory| {
        // A path of its own is never looked up again when it is started.
        let candidate = Path::new(if directory.is_empty() { "." } else { directory }).join(command);
        let found = dir.unwrap_or(Path::new("")).join(&candidate).metadata().ok()?;
        (!found.is_dir() && found.permissions().mode() & 0o111 != 0).then(|| candidate.into())
    })
}

/// A started process whose input stays open; the caller writes to it and owns its termination. A task of its own sees
/// the process to its end, whether or not anyone waits for it; dropping the handle only closes the input.
pub struct Handle {
    leader: Pid,
    /// Writes queue without waiting for the process to read them, as a protocol peer's messages must never block the
    /// caller. None once the input was closed.
    input: Mutex<Option<mpsc::UnboundedSender<String>>>,
    orders: Arc<Orders>,
    settled: signal::Receiver<Option<ExitResult>>,
}

impl Handle {
    /// The process leader; a sandbox launcher owns every descendant through it.
    pub fn pid(&self) -> Pid {
        self.leader
    }

    fn input(&self) -> std::sync::MutexGuard<'_, Option<mpsc::UnboundedSender<String>>> {
        self.input.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Writes to the process's input without waiting for the process to read it. Answers false once the input is
    /// closed or the process has ended.
    pub fn write(&self, data: String) -> bool {
        self.input().as_ref().is_some_and(|input| input.send(data).is_ok())
    }

    /// Closes the process's input once what was written reached it.
    pub fn end(&self) {
        self.input().take();
    }

    /// Stops the process group: it is asked to terminate and killed shortly after, and the result settles once
    /// termination is confirmed or the termination window passes.
    pub fn stop(&self) {
        self.orders.stop.notify_one();
    }

    /// The result, once the process and its group are gone or the termination window passed without proof.
    pub async fn wait(&self) -> ExitResult {
        let mut settled = self.settled.clone();
        let result = settled.wait_for(Option::is_some).await;
        // An owner that is gone without a result proved no end.
        result.ok().and_then(|result| result.clone()).unwrap_or_default()
    }
}

/// What the owner of a process is told from outside its task.
#[derive(Default)]
struct Orders {
    stop: Notify,
    /// Set before the stop it is the reason of.
    stalled: AtomicBool,
}

/// The group of a process that has an owner. It is killed when the owner is dropped before it saw the end, by a panic of
/// the output's consumer or the runtime's shutdown: no process goes on without its owner.
struct Group {
    leader: Pid,
    owned: bool,
}

impl Group {
    fn signal(&self, signal: Signal) {
        // A group that ended meanwhile needs none.
        let _ = kill_process_group(self.leader, signal);
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if self.owned {
            self.signal(Signal::KILL);
        }
    }
}

/// What a process wrote that is kept.
#[derive(Default)]
struct Collected {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    bytes: usize,
    overflow: bool,
}

/// The one task that owns a process: it alone waits for it, reads and feeds it, times it, signals it and settles its
/// result.
struct Owner {
    ctx: Ctx,
    group: Group,
    child: Child,
    orders: Arc<Orders>,
    timeout: Duration,
    termination: Duration,
    watch: Option<Watch>,
    wait: Option<Wait>,
    on_stdout: Option<OnStdout>,
    discard_stderr: bool,
    max_output_bytes: usize,
}

impl Owner {
    async fn run(mut self, queue: mpsc::UnboundedReceiver<String>, settle: signal::Sender<Option<ExitResult>>) {
        let result = self.settle(queue).await;
        let proven = result.terminated;
        settle.send_replace(Some(result));
        if !proven {
            // The process outlives its result. Once it exits it is still reaped, and what is left of its group ended.
            let _ = self.child.wait().await;
            terminate_group(self.group.leader, self.termination).await;
        }
        self.group.owned = false;
    }

    /// Sees the process to its proven end, or to the end of the termination window once it was stopped. What it reads
    /// and writes the process with is closed when it returns.
    async fn settle(&mut self, queue: mpsc::UnboundedReceiver<String>) -> ExitResult {
        let (group, orders, termination) = (&self.group, &*self.orders, self.termination);
        let collected = Mutex::new(Collected::default());
        let collect = |stream: fn(&mut Collected) -> &mut Vec<u8>, chunk: &[u8]| {
            let mut collected = collected.lock().unwrap_or_else(PoisonError::into_inner);
            collected.bytes += chunk.len();
            if collected.bytes <= self.max_output_bytes {
                stream(&mut collected).extend_from_slice(chunk);
            } else {
                collected.overflow = true;
                orders.stop.notify_one();
            }
        };
        let active = || {
            if let Some(watch) = &self.watch {
                watch.output();
            }
        };
        let mut on_stdout = self.on_stdout.take();
        let stdout = read(self.child.stdout.take(), |chunk| {
            active();
            match &mut on_stdout {
                Some(consume) => consume(chunk),
                None => collect(|collected| &mut collected.stdout, chunk),
            }
        });
        let stderr = read(self.child.stderr.take(), |chunk| {
            active();
            if !self.discard_stderr {
                collect(|collected| &mut collected.stderr, chunk);
            }
        });
        let input = feed(self.child.stdin.take(), queue);
        let exit = async {
            // The input of a process that exited is closed, as nothing can read it any more.
            tokio::select! {
                biased;
                status = self.child.wait() => status,
                never = async { input.await; pending::<Infallible>().await } => match never {},
            }
        };

        let (mut timed_out, mut aborted) = (false, false);
        let (code, terminated) = {
            let mut end = pin!(async {
                let (status, (), ()) = tokio::join!(exit, stdout, stderr);
                // A process a signal ended has no exit code.
                let code = status.ok().and_then(|status| status.code());
                (code, terminate_group(group.leader, termination).await)
            });
            let mut stop = pin!(async {
                orders.stop.notified().await;
                group.signal(Signal::TERM);
                let patience = Duration::from_millis(500).min(termination / 4);
                sleep(patience).await;
                group.signal(Signal::KILL);
                sleep(termination - patience).await;
            });
            let mut timeout = pin!(sleep(self.timeout));
            let mut ended = pin!(self.ctx.done());
            loop {
                // The process's output comes last: reading much of it must not hold up a stop.
                tokio::select! {
                    biased;
                    () = &mut stop => break (None, false),
                    () = &mut timeout, if !timed_out => timed_out = true,
                    _ = &mut ended, if !aborted => aborted = true,
                    end = &mut end => break end,
                }
                orders.stop.notify_one();
            }
        };
        if let Some(wait) = &self.wait {
            wait.end();
        }
        let collected = collected.into_inner().unwrap_or_else(PoisonError::into_inner);
        ExitResult {
            code,
            stdout: text(collected.stdout),
            stderr: text(collected.stderr),
            terminated,
            timed_out,
            aborted,
            overflow: collected.overflow,
            stalled: self.orders.stalled.load(Ordering::Acquire),
        }
    }
}

/// Reads a stream to its end.
async fn read(stream: Option<impl AsyncRead + Unpin>, mut consume: impl FnMut(&[u8])) {
    let Some(mut stream) = stream else { return };
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(count @ 1..) = stream.read(&mut buffer).await {
        consume(&buffer[..count]);
    }
}

/// Writes what is queued to the input in order, and closes both once the queue was closed and is empty, or the process
/// closed its input and reads nothing more.
async fn feed(input: Option<impl AsyncWrite + Unpin>, mut queue: mpsc::UnboundedReceiver<String>) {
    let Some(mut input) = input else { return };
    while let Some(data) = queue.recv().await {
        if input.write_all(data.as_bytes()).await.is_err() {
            return;
        }
    }
}

fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}
