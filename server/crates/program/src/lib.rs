//! How the server's programs start and end.
//!
//! A program's `main` only waits: its work runs on the worker threads of [`run`]'s runtime, whose stacks hold the large
//! futures of a publication or a merge. A Lambda function answers its invocations with [`answer`]. [`answer_events`] is the
//! whole of a function that answers JSON and, outside Lambda, runs one event for development.

use std::io;
use std::process::ExitCode;

use base::Result;
use ctx::{Ctx, Settled};
use lambda::{Answer, Failure};
use logging::Log;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};

/// The stack of a worker thread; polling an unoptimized publication takes more than the 2 MiB of a thread by default.
const STACK: usize = 8 * 1024 * 1024;

/// Runs a program's work and answers what it ended with. What the program left running ends with the process.
pub fn run<T: Send + 'static>(work: impl Future<Output = T> + Send + 'static) -> T {
    wait(async { Settled::spawn(work).join().await })
}

/// Waits on this thread for what runs on the worker threads.
fn wait<T>(work: impl Future<Output = T>) -> T {
    logging::hide_panic_messages();
    let runtime = Builder::new_multi_thread().thread_stack_size(STACK).enable_all().build();
    let runtime = runtime.expect("the threads and the polling of a process that just started");
    let ended = runtime.block_on(work);
    runtime.shutdown_background();
    ended
}

/// Answers the invocations of the Lambda function this process is, until the Runtime API cannot be reached.
pub fn answer<F>(log: &Log, handler: impl Fn(Ctx, Vec<u8>) -> F) -> ExitCode
where
    F: Future<Output = Result<Answer, Failure>> + Send + 'static,
{
    let answers = lambda::run(async |ctx, event| Settled::spawn(handler(ctx.clone(), event.to_vec())).join().await);
    if wait(answers).is_err() {
        log.error("milo_function_stopped", &[]);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

/// Answers each event with the JSON text the handler makes of it: in Lambda those of the function's invocations, elsewhere
/// the one `local` reads. That answer is a line of the standard output; a failure is `<failed> (<its message>).` on the
/// standard error and the exit status 1.
pub fn answer_events<F>(
    log: &Log,
    local: impl FnOnce() -> io::Result<Vec<u8>>,
    failed: &str,
    handler: impl Fn(Ctx, Vec<u8>) -> F,
) -> ExitCode
where
    F: Future<Output = Result<String, Failure>> + Send + 'static,
{
    if lambda::is_function() {
        return answer(log, |ctx, event| {
            let answered = handler(ctx, event);
            async { answered.await.map(Answer::Json) }
        });
    }
    let Ok(event) = local() else {
        eprintln!("The event could not be read.");
        return ExitCode::FAILURE;
    };
    match run(handler(Ctx::background(), event)) {
        Ok(answer) => {
            println!("{answer}");
            ExitCode::SUCCESS
        }
        Err(failure) => {
            eprintln!("{failed} ({failure}).");
            ExitCode::FAILURE
        }
    }
}

/// The program's log on the standard error, as its environment sets it.
pub fn log() -> Log {
    Log::new(io::stderr(), |name| std::env::var(name).ok())
}

/// Is over once the program is asked to stop, by SIGINT or SIGTERM. From this call on neither ends the process by itself.
pub fn stopped() -> Result<impl Future<Output = ()> + Send + 'static> {
    let (mut interrupted, mut terminated) = (signal(SignalKind::interrupt())?, signal(SignalKind::terminate())?);
    Ok(async move {
        tokio::select! {
            _ = interrupted.recv() => {}
            _ = terminated.recv() => {}
        }
    })
}
