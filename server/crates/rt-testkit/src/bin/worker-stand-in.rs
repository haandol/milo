//! A stand-in for `runtime-worker` that speaks the worker's side of the channel: one JSON document per line on the
//! descriptor 3 it inherits. It follows the plan in the directory its first argument names. See
//! `rt_testkit::worker_stand_in`.

use std::fs::OpenOptions;
use std::io::{Write, stdin, stdout};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio, exit};
use std::thread::sleep;
use std::time::Duration;

use jsjson::{Object, obj};
use rt_testkit::worker_stand_in::{LOG, PLAN, Plan, Step};
use rustix::net::{Shutdown, shutdown};

/// Starts the program again as the same process with the channel as its standard streams, as only a shell can hand it
/// over without unsafe code. The redirection is a command of its own: for one of the program itself, some shells keep a
/// copy of the channel open.
const CONNECT: &str = r#"exec <&3 >&3 3>&-; exec "$0" "$1" connected"#;

fn main() {
    let itself = std::env::current_exe().expect("a program has a path");
    let mut args = std::env::args_os().skip(1);
    let directory = PathBuf::from(args.next().expect("the directory is named"));
    if args.next().is_none() {
        let error = Command::new("/bin/sh").args(["-c", CONNECT]).arg(itself).arg(directory).exec();
        panic!("the shell does not start: {error}");
    }
    let plan = std::fs::read(directory.join(PLAN)).expect("the plan is there");
    let plan: Plan = jsjson::decode(&plan).expect("the plan is one");
    let worker = Worker { directory };
    worker.log(obj! { "pid" => std::process::id() });
    worker.follow(&plan.start);
    // The channel ends for a worker the task disconnected, also in the middle of a line.
    for line in stdin().lines().map_while(Result::ok) {
        let message = jsjson::parse(&line).expect("the task sends JSON");
        let steps = match message.member("type").as_js().and_then(|kind| kind.to_str()) {
            Some("launch") => &plan.launch,
            Some("run") => &plan.run,
            Some("cancel") => &plan.cancel,
            Some("stall") => &plan.stall,
            _ => panic!("the task sends no such message"),
        };
        worker.log(obj! { "received" => message });
        worker.follow(steps);
    }
    worker.follow(&plan.end);
}

struct Worker {
    directory: PathBuf,
}

impl Worker {
    fn log(&self, entry: Object) {
        let mut log = OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.directory.join(LOG))
            .expect("the log can be opened");
        log.write_all(format!("{}\n", entry.to_json()).as_bytes()).expect("the log can be written");
    }

    fn follow(&self, steps: &[Step]) {
        for step in steps {
            match step {
                Step::Send(line) => {
                    // A task that is gone reads nothing more.
                    let mut channel = stdout().lock();
                    let _ = writeln!(channel, "{line}").and_then(|()| channel.flush());
                }
                Step::Wait(ms) => sleep(Duration::from_millis(*ms)),
                Step::Disconnect => shutdown(stdout(), Shutdown::Both).expect("the channel is a socket"),
                Step::Exit(code) => exit(*code),
                Step::Background(path) => {
                    let mut background = helper();
                    background.arg("append").arg(path);
                    background.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
                    self.log(obj! { "background" => start(background) });
                }
                Step::Apart => {
                    let mut apart = helper();
                    apart.args(["sleep", "30000"]).process_group(0);
                    self.log(obj! { "apart" => start(apart) });
                }
            }
        }
    }
}

fn helper() -> Command {
    Command::new(std::env::current_exe().expect("a program has a path").with_file_name("process-helper"))
}

/// Starts a process that outlives this one and answers its number.
fn start(mut command: Command) -> u32 {
    command.spawn().expect("the process starts").id()
}
