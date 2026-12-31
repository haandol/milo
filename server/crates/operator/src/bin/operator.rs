//! `operator <create-user|disable-user|check|runtime-check> [arguments]`; see [`operator`].

use std::process::ExitCode;

use ctx::Ctx;
use persistence::Environment;

fn main() -> ExitCode {
    let arguments: Vec<_> =
        std::env::args_os().skip(1).map(|argument| argument.to_string_lossy().into_owned()).collect();
    let ended = program::run(async move {
        let environment = Environment::of_process();
        operator::run(&Ctx::background(), &arguments, &environment, &mut std::io::stdout()).await
    });
    if let Err(error) = ended {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
