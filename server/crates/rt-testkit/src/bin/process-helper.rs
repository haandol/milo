//! A child process that does what its first argument names.

use std::fs::OpenOptions;
use std::io::{Write, stdin, stdout};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::sleep;
use std::time::Duration;

const HOUR: Duration = Duration::from_secs(3600);

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["sleep", ms] => sleep(milliseconds(ms)),
        ["dots"] => {
            for _ in 0..6 {
                sleep(Duration::from_millis(100));
                print(".");
            }
        }
        // States that it is ready, then outlives every request to terminate.
        ["ignore-term"] => {
            signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::new(AtomicBool::new(false)))
                .expect("SIGTERM can be handled");
            print("ready\n");
            sleep(HOUR);
        }
        ["flood", bytes] => print(&"x".repeat(bytes.parse().expect("a number of bytes"))),
        ["secret-exit"] => {
            eprintln!("token=secret-value");
            return ExitCode::from(3);
        }
        ["print-after", ms, line] => {
            sleep(milliseconds(ms));
            print(&format!("{line}\n"));
        }
        // Prints a secret, assembled at run time, and passes only when answer.txt says after.
        ["check-answer"] => {
            let secret = ["TEST", "SECRET", "0f3a9c"].join("-");
            print(&secret);
            eprint!("{secret}");
            if std::fs::read("answer.txt").unwrap_or_default() != b"after" {
                return ExitCode::from(1);
            }
        }
        ["peer"] => {
            for line in stdin().lines() {
                print(&format!("got {}\n", line.expect("the input is text")));
            }
        }
        ["spawn-background", path] => {
            let itself = std::env::current_exe().expect("a program has a path");
            #[expect(clippy::zombie_processes, reason = "it runs until the whole group is ended")]
            let background = Command::new(itself)
                .args(["append", path])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("the background process starts");
            print(&format!("pids {} {}\n", std::process::id(), background.id()));
            sleep(HOUR);
        }
        // Starts a process outside its own group that holds its output open, and states its number.
        ["spawn-apart"] => {
            let itself = std::env::current_exe().expect("a program has a path");
            #[expect(clippy::zombie_processes, reason = "it outlives this one")]
            let apart = Command::new(itself)
                .args(["sleep", "30000"])
                .stdin(Stdio::null())
                .process_group(0)
                .spawn()
                .expect("the process starts");
            print(&format!("{}\n", apart.id()));
            sleep(HOUR);
        }
        ["append", path] => append(Path::new(path)),
        ["env"] => {
            for (name, value) in std::env::vars() {
                print(&format!("{name}={value}\n"));
            }
        }
        _ => return ExitCode::from(2),
    }
    ExitCode::SUCCESS
}

fn milliseconds(text: &str) -> Duration {
    Duration::from_millis(text.parse().expect("a number of milliseconds"))
}

/// Writes at once: a pipe has no lines to wait for. A reader that is gone is none of its business.
fn print(text: &str) {
    let mut out = stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

/// Appends to the file until it is ended.
fn append(path: &Path) -> ! {
    loop {
        if let Ok(mut file) = OpenOptions::new().append(true).create(true).open(path) {
            let _ = file.write_all(b"x");
        }
        sleep(Duration::from_millis(5));
    }
}
