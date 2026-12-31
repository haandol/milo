//! `api [--listen <address>]`; see [`api`].

use std::process::ExitCode;
use std::sync::Arc;

use api::Assembled;
use base::Result;
use ctx::Ctx;
use futures::FutureExt;
use futures::future::BoxFuture;
use httpapp::gateway::{Function, Server};
use lambda::Answer;
use logging::Log;
use persistence::Environment;

fn main() -> ExitCode {
    let log = program::log();
    if lambda::is_function() {
        return answer_function(&log);
    }
    let environment = Environment::of_process();
    let arguments: Vec<_> =
        std::env::args_os().skip(1).map(|argument| argument.to_string_lossy().into_owned()).collect();
    let listen = match api::listen_address(&arguments, &environment) {
        Ok(listen) => listen,
        Err(usage) => {
            eprintln!("{usage}");
            return ExitCode::from(2);
        }
    };
    let serving = log.clone();
    let served = program::run(async move {
        let (ctx, stop) = Ctx::background().with_cancel();
        let stopped = program::stopped()?;
        tokio::spawn(async move {
            stopped.await;
            stop.cancel();
        });
        api::serve(&ctx, &environment, &listen, &serving).await
    });
    if served.is_err() {
        // The cause stays out of the log: it may carry a detail of the environment or of a provider.
        log.error("milo_api_start_failed", &[]);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn answer_function(log: &Log) -> ExitCode {
    let function = Arc::new(Function::new(load, log.clone()));
    program::answer(log, |ctx, event| {
        let function = function.clone();
        async move { Ok(Answer::Http(function.respond(&ctx, &event).await)) }
    })
}

fn load(ctx: &Ctx) -> BoxFuture<'_, Result<Arc<dyn Server>>> {
    let environment = Environment::of_process();
    async move { Ok(Assembled::load(ctx, &environment).await?.app as Arc<dyn Server>) }.boxed()
}
