use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{Read, Write, pipe};
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};
use std::os::unix::fs::symlink;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cruntime::RuntimeError;
use ctx::Ctx;
use rt_process::watch::Watch;
use rt_process::{ExitResult, Handle, OnStdout, Options, Pid, RuntimeFailure, inherited, pause_tree, run, start};
use rt_testkit::program;
use rustix::io::Errno;
use tokio::sync::mpsc;
use tokio::time::sleep;

const SECOND: Duration = Duration::from_secs(1);

fn helper() -> OsString {
    program("process-helper").into()
}

fn within(timeout: Duration) -> Options {
    Options { timeout, ..Options::default() }
}

async fn helped(options: Options, args: &[&str]) -> ExitResult {
    run(&Ctx::background(), helper(), args, options).await.unwrap()
}

fn started(options: Options, args: &[&str]) -> Handle {
    start(&Ctx::background(), helper(), args, options).unwrap()
}

/// Sends each whole line of the standard output to the test.
fn lines() -> (OnStdout, mpsc::UnboundedReceiver<String>) {
    let (send, receive) = mpsc::unbounded_channel();
    let mut pending = Vec::new();
    let consume = move |chunk: &[u8]| {
        pending.extend_from_slice(chunk);
        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
            let line = pending.drain(..=end).collect::<Vec<_>>();
            let _ = send.send(String::from_utf8(line).unwrap().trim_end().to_owned());
        }
    };
    (Box::new(consume), receive)
}

async fn line(lines: &mut mpsc::UnboundedReceiver<String>) -> String {
    tokio::time::timeout(5 * SECOND, lines.recv()).await.expect("no line came in time").expect("the output ended")
}

/// Whether no process has the number. A process that ended is gone once its parent waited for it.
fn gone(pid: Pid) -> bool {
    rustix::process::test_kill_process(pid) == Err(Errno::SRCH)
}

async fn eventually(limit: Duration, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + limit;
    while !condition() {
        assert!(Instant::now() < deadline, "the condition was not reached in time");
        sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn a_process_is_stopped_as_stalled_only_on_an_order_once_it_wrote_nothing_for_that_long() {
    let stall = Duration::from_millis(200);
    // A quiet process is never timed for a stall: without an order it runs to its own end.
    let unordered = Watch::default();
    let options = Options { watch: Some(unordered.clone()), ..within(10 * SECOND) };
    let quiet = helped(options, &["sleep", "600"]).await;
    assert!(!quiet.stalled && quiet.terminated && quiet.code == Some(0), "{quiet:?}");
    assert_eq!(unordered.quiet(), None, "an ended process still waits");

    // The conductor step's order stops a process that wrote nothing for the stall time.
    let watch = Watch::default();
    let options = Options { watch: Some(watch.clone()), termination: Some(2 * SECOND), ..within(10 * SECOND) };
    let silent = started(options, &["sleep", "10000"]);
    assert!(!watch.stall(stall), "a process quiet for less than the stall time was stopped");
    eventually(5 * SECOND, || watch.quiet() >= Some(stall)).await;
    assert!(watch.stall(stall), "a process quiet for the stall time was not stopped");
    assert_eq!(watch.quiet(), None, "the quiet time grows while the process is stopped");
    let stalled = silent.wait().await;
    assert!(stalled.stalled && stalled.terminated && !stalled.timed_out, "{stalled:?}");

    // Output keeps the quiet time short, so an order for more than that leaves the process running.
    let watch = Watch::default();
    let (send, mut dots) = mpsc::unbounded_channel();
    let on_stdout: OnStdout = Box::new(move |chunk| send.send(chunk.to_vec()).unwrap());
    let begun = Instant::now();
    let options = Options { watch: Some(watch.clone()), on_stdout: Some(on_stdout), ..within(10 * SECOND) };
    let talking = started(options, &["dots"]);
    for _ in 0..3 {
        assert_eq!(dots.recv().await.unwrap(), b".");
    }
    assert!(!watch.stall(begun.elapsed()), "a writing process was stopped as stalled");
    let written = talking.wait().await;
    assert!(!written.stalled && written.terminated && written.code == Some(0), "{written:?}");
}

/// Nothing goes on without its owner, whatever ended that.
#[tokio::test]
async fn a_process_whose_output_the_consumer_failed_on_is_ended_unproven() {
    let on_stdout: OnStdout = Box::new(|_| panic!("the consumer failed"));
    let failed = started(Options { on_stdout: Some(on_stdout), ..within(10 * SECOND) }, &["ignore-term"]);
    assert_eq!(failed.wait().await, ExitResult::default());
    assert!(!failed.write("late\n".to_owned()));
    eventually(5 * SECOND, || gone(failed.pid())).await;
}

#[tokio::test]
async fn an_ignoring_process_group_ends_within_the_cleanup_limit() {
    let (ctx, abort) = Ctx::background().with_cancel();
    let (on_stdout, mut lines) = lines();
    let options = Options { termination: Some(2 * SECOND), on_stdout: Some(on_stdout), ..within(10 * SECOND) };
    let work = start(&ctx, helper(), ["ignore-term"], options).unwrap();
    assert_eq!(line(&mut lines).await, "ready");
    let ordered = Instant::now();
    abort.cancel();
    let stopped = work.wait().await;
    assert!(stopped.aborted && stopped.terminated && stopped.code.is_none(), "{stopped:?}");
    assert!(ordered.elapsed() < Duration::from_millis(2_500), "termination took {:?}", ordered.elapsed());
}

#[tokio::test]
async fn output_past_its_bound_is_dropped_and_stops_the_process() {
    let options = Options { max_output_bytes: Some(32), ..within(SECOND) };
    let result = helped(options, &["flood", "10000"]).await;
    assert!(result.overflow && result.terminated, "{result:?}");
    assert_eq!(result.stdout, "");
    let bounded = Options { max_output_bytes: Some(32), ..within(5 * SECOND) };
    let result = helped(bounded, &["flood", "32"]).await;
    assert!(!result.overflow && result.stdout.len() == 32, "{result:?}");
}

#[tokio::test]
async fn a_process_is_stopped_at_its_deadline() {
    let options = Options { termination: Some(2 * SECOND), ..within(Duration::from_millis(200)) };
    let result = helped(options, &["sleep", "10000"]).await;
    let expected = ExitResult { timed_out: true, terminated: true, ..ExitResult::default() };
    assert_eq!(result, expected);
}

#[tokio::test]
async fn a_cold_process_is_waited_for_beyond_ten_seconds_within_its_timeout() {
    // No limit but the caller's timeout bounds a process: a cold CLI may report its version late.
    let ctx = Ctx::background().with_timeout(60 * SECOND);
    // Any late line will do; a synthetic release keeps this test independent of the pinned CLI.
    let args = ["print-after", "12000", "codex-cli 9.9.9"];
    let result = run(&ctx, helper(), args, within(60 * SECOND)).await.unwrap();
    assert!(result.code == Some(0) && !result.timed_out, "{result:?}");
    assert_eq!(result.stdout, "codex-cli 9.9.9\n");
}

#[tokio::test]
async fn the_result_says_how_a_process_ended_without_the_output_it_discarded() {
    let streamed = Arc::new(Mutex::new(Vec::new()));
    let seen = streamed.clone();
    let options = Options {
        discard_stderr: true,
        on_stdout: Some(Box::new(move |chunk| seen.lock().unwrap().extend_from_slice(chunk))),
        ..within(10 * SECOND)
    };
    let result = helped(options, &["secret-exit"]).await;
    assert_eq!(result, ExitResult { code: Some(3), terminated: true, ..ExitResult::default() });
    assert!(streamed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_process_runs_in_its_working_directory_and_its_exit_code_and_output_are_answered() {
    let root = tempfile::tempdir().unwrap();
    for (content, code) in [("after", 0), ("before", 1)] {
        std::fs::write(root.path().join("answer.txt"), content).unwrap();
        let options = Options { dir: Some(root.path().to_owned()), ..within(5 * SECOND) };
        let result = helped(options, &["check-answer"]).await;
        assert!(result.code == Some(code) && result.terminated, "{content}: {result:?}");
        // The output is the caller's, privately: its debug text states none of it.
        assert_eq!((&*result.stdout, &*result.stderr), ("TEST-SECRET-0f3a9c", "TEST-SECRET-0f3a9c"));
        assert!(!format!("{result:?}").contains("SECRET"));
    }
}

#[tokio::test]
async fn output_that_is_not_utf8_is_read_with_replacement_characters() {
    let script = r"printf 'a\360\237\230b\377'";
    let result = run(&Ctx::background(), "sh", ["-c", script], within(5 * SECOND)).await.unwrap();
    assert_eq!(result.stdout, "a\u{FFFD}b\u{FFFD}");
}

#[tokio::test]
async fn the_input_stays_open_for_a_protocol_peer() {
    let (on_stdout, mut lines) = lines();
    let options = Options { discard_stderr: true, on_stdout: Some(on_stdout), ..within(10 * SECOND) };
    let peer = started(options, &["peer"]);
    for message in ["initialize", "thread/start"] {
        assert!(peer.write(format!("{message}\n")), "writing {message} was refused");
        assert_eq!(line(&mut lines).await, format!("got {message}"));
    }
    // What was written before the end still arrives.
    assert!(peer.write("last\n".to_owned()));
    peer.end();
    assert!(!peer.write("late\n".to_owned()), "a write after the input closed was accepted");
    assert_eq!(line(&mut lines).await, "got last");
    let result = peer.wait().await;
    assert_eq!(result, ExitResult { code: Some(0), terminated: true, ..ExitResult::default() });
}

#[tokio::test]
async fn a_write_never_waits_for_the_process_and_is_refused_once_it_ended() {
    let silent = started(within(10 * SECOND), &["sleep", "10000"]);
    // Far more than a pipe holds.
    assert!(silent.write("x".repeat(4 * 1024 * 1024)));
    silent.stop();
    assert!(silent.wait().await.terminated);
    assert!(!silent.write("after\n".to_owned()), "a write after the process ended was accepted");
}

#[tokio::test]
async fn run_writes_the_input_and_closes_it() {
    let options = Options { input: "one\ntwo\n".to_owned(), ..within(5 * SECOND) };
    let result = helped(options, &["peer"]).await;
    assert_eq!((result.code, &*result.stdout), (Some(0), "got one\ngot two\n"));
}

/// Starts a process that appends to `activity` in the background, and waits until it did.
async fn with_background(activity: &std::path::Path) -> (Handle, [Pid; 2]) {
    let (on_stdout, mut lines) = lines();
    let options = Options { on_stdout: Some(on_stdout), ..within(30 * SECOND) };
    let handle = started(options, &["spawn-background", activity.to_str().unwrap()]);
    let pids = line(&mut lines).await;
    let pids: Vec<Pid> = pids.split(' ').skip(1).filter_map(|pid| Pid::from_raw(pid.parse().unwrap())).collect();
    eventually(5 * SECOND, || size(activity) > 0).await;
    (handle, pids.try_into().unwrap())
}

fn size(path: &std::path::Path) -> u64 {
    path.metadata().map_or(0, |file| file.len())
}

#[tokio::test]
async fn stop_ends_the_whole_group() {
    let root = tempfile::tempdir().unwrap();
    let (handle, [leader, background]) = with_background(&root.path().join("activity.log")).await;
    assert_eq!(handle.pid(), leader);
    handle.stop();
    let result = handle.wait().await;
    assert!(result.terminated && result.code.is_none(), "{result:?}");
    eventually(2 * SECOND, || gone(leader) && gone(background)).await;
}

/// A tree is read from `/proc`, which only Linux has.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn every_process_of_the_tree_is_paused_until_it_is_resumed() {
    let root = tempfile::tempdir().unwrap();
    let activity = root.path().join("activity.log");
    let (handle, _) = with_background(&activity).await;
    // While checks run nothing of the session may write to the workspace.
    assert!(pause_tree(handle.pid()).await, "the session's tree did not settle");
    let before = size(&activity);
    sleep(Duration::from_millis(200)).await;
    assert_eq!(size(&activity), before, "the paused tree wrote");
    rt_process::resume_tree(handle.pid());
    eventually(5 * SECOND, || size(&activity) > before).await;
    // A paused session is ended as well: the kill reaches stopped processes.
    assert!(pause_tree(handle.pid()).await);
    handle.stop();
    assert!(handle.wait().await.terminated);
}

#[tokio::test]
async fn a_missing_root_is_not_paused() {
    // Past the kernel's largest process number, so no process has it.
    assert!(!pause_tree(Pid::from_raw((1 << 22) + 7).unwrap()).await);
}

#[tokio::test]
async fn stop_ends_a_silent_peer_whose_input_is_open() {
    let options = Options { discard_stderr: true, on_stdout: Some(Box::new(|_| {})), ..within(10 * SECOND) };
    let peer = started(options, &["sleep", "10000"]);
    peer.stop();
    assert_eq!(peer.wait().await, ExitResult { terminated: true, ..ExitResult::default() });
    assert!(gone(peer.pid()));
}

#[tokio::test]
async fn a_process_reaches_its_end_when_nobody_waits_for_it() {
    let root = tempfile::tempdir().unwrap();
    let done = root.path().join("done");
    let script = format!("sleep 0.2; echo done > '{}'", done.display());
    let handle = start(&Ctx::background(), "sh", ["-c", &script], within(5 * SECOND)).unwrap();
    let leader = handle.pid();
    drop(handle);
    eventually(5 * SECOND, || done.exists() && gone(leader)).await;
}

#[test]
fn a_process_does_not_outlive_the_runtime_of_its_owner() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let handle = runtime.block_on(async { started(within(3600 * SECOND), &["sleep", "3600000"]) });
    drop(runtime);
    // Its owner is gone: this test waits for it, unless the runtime of another test did.
    let ended = || match rustix::process::waitpid(Some(handle.pid()), rustix::process::WaitOptions::NOHANG) {
        Ok(None) => false,
        Ok(Some((_, status))) => status.signaled(),
        Err(error) => error == Errno::CHILD,
    };
    let deadline = Instant::now() + 5 * SECOND;
    while !ended() {
        assert!(Instant::now() < deadline, "the process outlived its owner");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A process outside the group holds the output open, so the end of everything the process started is not proven.
#[tokio::test]
async fn an_end_that_was_not_proven_settles_as_such_when_the_termination_window_passed() {
    let (on_stdout, mut lines) = lines();
    let options = Options {
        termination: Some(Duration::from_millis(300)),
        on_stdout: Some(on_stdout),
        ..within(10 * SECOND)
    };
    let handle = started(options, &["spawn-apart"]);
    let apart = Pid::from_raw(line(&mut lines).await.parse().unwrap()).unwrap();
    handle.stop();
    let result = handle.wait().await;
    assert_eq!(result, ExitResult::default());
    assert!(!handle.write("late\n".to_owned()));
    rustix::process::kill_process(apart, rustix::process::Signal::KILL).unwrap();
}

#[tokio::test]
async fn a_cancelled_or_unbudgeted_process_is_refused_and_a_missing_tool_reported() {
    let (cancelled, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    let background = Ctx::background();
    let missing = OsString::from("milo-missing-tool");
    let directory = std::env::temp_dir().into_os_string();
    for (ctx, command, timeout, code) in [
        (&cancelled, helper(), SECOND, RuntimeError::Cancelled),
        (&background, helper(), Duration::ZERO, RuntimeError::BudgetExhausted),
        (&background, missing, SECOND, RuntimeError::ToolUnavailable),
        (&background, "".into(), SECOND, RuntimeError::ToolUnavailable),
        (&background, directory, SECOND, RuntimeError::ToolUnavailable),
    ] {
        let error = start(ctx, &command, ["sleep", "0"], within(timeout)).err().expect("it started");
        assert_eq!(RuntimeFailure::code_of(&error), Some(code), "{command:?}");
        assert_eq!(error.to_string(), code.as_str());
    }
}

#[tokio::test]
async fn a_command_is_looked_up_on_the_child_s_own_path_from_its_working_directory() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("tools")).unwrap();
    // A copy could not be started while the child of another test still holds it open for writing.
    symlink(helper(), root.path().join("tools/own-tool")).unwrap();
    for path in ["tools", "/missing:tools:/usr/bin"] {
        let options = Options {
            dir: Some(root.path().to_owned()),
            env: [("PATH".to_owned(), path.to_owned())].into(),
            ..within(5 * SECOND)
        };
        let result = run(&Ctx::background(), "own-tool", ["env"], options).await.unwrap();
        assert!(result.stdout.contains(&format!("PATH={path}\n")), "{result:?}");
    }
    let elsewhere = start(&Ctx::background(), "own-tool", ["env"], within(SECOND));
    assert!(elsewhere.is_err());
    // The command keeps the name it was given.
    let result = run(&Ctx::background(), "sh", ["-c", "echo $0"], within(SECOND)).await.unwrap();
    assert_eq!(result.stdout, "sh\n");
}

#[tokio::test]
async fn children_inherit_only_the_command_environment() {
    assert!(std::env::var_os("HOME").is_some(), "this process has a variable a child could inherit");
    let options = Options { env: [("ADDED".to_owned(), "1".to_owned())].into(), ..within(5 * SECOND) };
    let result = helped(options, &["env"]).await;
    let expected = ["ADDED=1", "PATH=/usr/local/bin:/usr/bin:/bin", "LANG=C.UTF-8", "LC_ALL=C.UTF-8"];
    assert_eq!(result.stdout.lines().collect::<BTreeSet<_>>(), expected.into());
}

#[tokio::test]
async fn extra_files_are_the_descriptors_from_three_and_the_parent_keeps_no_copy() {
    let (command_reader, mut command) = pipe().unwrap();
    let (mut response, response_writer) = pipe().unwrap();
    command.write_all(b"ping").unwrap();
    drop(command);
    // The child reads descriptor 3 and writes descriptor 4, so the order of the files is the order of the descriptors.
    let options =
        Options { extra_files: vec![command_reader.into(), response_writer.into()], ..within(10 * SECOND) };
    let result = run(&Ctx::background(), "bash", ["-c", "cat <&3 >&4"], options).await.unwrap();
    assert!(result.code == Some(0) && result.terminated, "{result:?}");
    // With the child gone and this process's copy closed no writer is left, so the reader sees the end.
    let read = tokio::task::spawn_blocking(move || {
        let mut text = String::new();
        response.read_to_string(&mut text).map(|_| text)
    });
    let read = tokio::time::timeout(5 * SECOND, read).await.expect("a writer is left");
    assert_eq!(read.unwrap().unwrap(), "ping");
}

#[tokio::test]
async fn extra_files_are_closed_when_the_process_cannot_start() {
    let (cancelled, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    let background = Ctx::background();
    let root = tempfile::tempdir().unwrap();
    let absent = root.path().join("absent").into_os_string();
    for (ctx, command, timeout) in [
        (&cancelled, helper(), SECOND),
        (&background, helper(), Duration::ZERO),
        (&background, "milo-missing-tool".into(), SECOND),
        (&background, absent, SECOND),
    ] {
        let (mut reader, writer) = pipe().unwrap();
        let options = Options { extra_files: vec![writer.into()], ..within(timeout) };
        assert!(start(ctx, &command, ["sleep", "0"], options).is_err(), "{command:?} started");
        // A copy left open would hold the reader up for ever.
        let read = tokio::task::spawn_blocking(move || reader.read(&mut [0]));
        let read = tokio::time::timeout(5 * SECOND, read).await.expect("a passed descriptor stayed open");
        assert_eq!(read.unwrap().unwrap(), 0);
    }
}

#[test]
fn a_passed_descriptor_is_taken_over_once_and_one_of_this_program_never() {
    let (reader, writer) = pipe().unwrap();
    assert!(inherited(reader.as_raw_fd()).is_none(), "a descriptor this program opened was taken");
    // As it is in a program it was passed to.
    let writer = OwnedFd::from(writer);
    rustix::io::fcntl_setfd(&writer, rustix::io::FdFlags::empty()).unwrap();
    let number = writer.into_raw_fd();
    let taken = inherited(number).expect("a passed descriptor");
    assert_eq!(taken.as_raw_fd(), number);
    assert!(inherited(number).is_none(), "a descriptor was taken twice");
    assert!(rustix::io::fcntl_getfd(&taken).unwrap().contains(rustix::io::FdFlags::CLOEXEC));
    for number in [-1, 0, 1, 2, 9_999] {
        assert!(inherited(number).is_none(), "{number}");
    }
}
