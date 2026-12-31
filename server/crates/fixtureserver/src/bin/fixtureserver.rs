//! `fixtureserver [-port <port>] [-flow <name> | -flow all]`; see [`fixtureserver`].

use std::process::ExitCode;

use ctx::Ctx;
use fixtureserver::Arguments;
use persistence::Environment;

fn main() -> ExitCode {
    let arguments: Vec<_> =
        std::env::args_os().skip(1).map(|argument| argument.to_string_lossy().into_owned()).collect();
    let arguments = match Arguments::read(&arguments) {
        Ok(arguments) => arguments,
        Err(usage) => {
            eprintln!("{usage}");
            return ExitCode::from(2);
        }
    };
    let ended = program::run(async move {
        let (ctx, stop) = Ctx::background().with_cancel();
        let stopped = program::stopped()?;
        tokio::spawn(async move {
            stopped.await;
            stop.cancel();
        });
        fixtureserver::run(&ctx, arguments, &Environment::of_process()).await
    });
    match ended {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("fixture: {error}");
            ExitCode::FAILURE
        }
    }
}
