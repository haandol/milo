//! How the runtime's own executables run.

use base::{Result, ResultExt};
use tokio::runtime::{Builder, Handle, RuntimeFlavor};
use tokio::task::{JoinHandle, spawn_blocking};

/// Runs an executable's work and answers once it ended, whatever its threads still wait for.
///
/// Looking up a name takes as long as the system's resolver does, seconds after whoever asked gave up. Nothing waits for
/// that, so a stopped worker is gone as soon as its work is.
pub fn run_executable<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    // Several threads whatever the CPUs, since one task may hold its thread while it checks a document. What holds one for
    // longer runs apart (see `spawn_apart`).
    let runtime =
        Builder::new_multi_thread().worker_threads(4).enable_all().build().context("start the threads")?;
    let ended = runtime.block_on(work);
    runtime.shutdown_background();
    ended
}

/// Spawns work that reads, checks and writes files between its waits: it runs on a thread of its own, so that however long
/// its file work takes, the runtime's threads hear the task, answer the health check and keep the deadlines.
///
/// A task of the runtime cannot promise that. The thread that waits for sockets and timers wakes the task and then runs it
/// itself, and while the task holds that thread nobody waits for them, though every other thread is idle.
pub fn spawn_apart<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> JoinHandle<T> {
    let runtime = Handle::current();
    if runtime.runtime_flavor() == RuntimeFlavor::CurrentThread {
        // Its one thread is the one that waits, and only that one moves a paused clock.
        return tokio::spawn(work);
    }
    spawn_blocking(move || runtime.block_on(work))
}
