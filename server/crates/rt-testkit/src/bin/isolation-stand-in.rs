//! Records how it was started beside the link it was started by, and answers as the command it was asked to run in the
//! isolation would. See `rt_testkit::isolation_stand_in`.

use std::fs::{self, OpenOptions};
use std::io::{Write, stdout};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::thread::sleep;
use std::time::Duration;

use rt_testkit::isolation_stand_in::{ANSWERS, APP_SERVER, Answers, HELD, HOLD, LAUNCHES};

fn main() {
    let mut args = std::env::args();
    let link = args.next().expect("a launcher is started by a path");
    let directory = Path::new(&link).parent().expect("the link is in a directory");
    let args: Vec<String> = args.collect();
    let launch = jsjson::encode(&args).expect("arguments are written as JSON") + "\n";
    let mut launches =
        OpenOptions::new().append(true).create(true).open(directory.join(LAUNCHES)).expect("a new record");
    launches.write_all(launch.as_bytes()).expect("the launch is recorded");

    let has = |argument: &str| args.iter().any(|given| given == argument);
    if has("app-server") {
        let server = std::env::current_exe().expect("a program has a path").with_file_name("codex-app-server");
        let error = Command::new(server).arg(directory.join(APP_SERVER)).exec();
        panic!("the app-server does not start: {error}");
    }
    if has(HOLD) {
        // Whoever waits for the file finds the whole number in it.
        let written = directory.join("held-number");
        fs::write(&written, std::process::id().to_string()).expect("the number is written");
        fs::rename(written, directory.join(HELD)).expect("the number is told");
        sleep(Duration::from_secs(3600));
    }
    let answers = fs::read(directory.join(ANSWERS)).expect("the answers are there");
    let answers: Answers = jsjson::decode(&answers).expect("the answers are ones");
    let given = answers.given.iter().find(|(argument, _)| has(argument));
    let answer = given.map_or(&answers.otherwise, |(_, answer)| answer);
    stdout().write_all(answer.as_bytes()).expect("the answer is printed");
}
