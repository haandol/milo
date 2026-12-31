//! The side's script run by bash on this host, with a stand-in for the browser, and this process as the application's
//! port.

#![cfg(target_os = "linux")]

use std::fs;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use base::Result;
use ctx::Ctx;
use domain::{UiAccountValue, account_value_forms, accounts_json};
use rt_browser::uitest::{Launch, SIDE_STEPS, Side, SideReason, TestReason, TestRun, run_side, script};
use rt_process::ExitResult;
use rt_sandbox::sandbox::{CommandOptions, Isolation, Options};
use serde::Deserialize;
use tempfile::{TempDir, tempdir};
use tokio::net::{TcpListener, TcpSocket};

use crate::declared::{account, go_to, member, strings, test};

/// A stand-in for the browser. It is a file of its own, as a file a test just wrote cannot always be started.
const BROWSER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/it/browser.sh");

/// Runs a side's command without an isolation.
struct Host;

#[async_trait]
impl Isolation for Host {
    fn options(&self) -> &Options {
        unreachable!("a side only runs its command")
    }

    async fn command(
        &self,
        ctx: &Ctx,
        workspace: &Path,
        command: &[String],
        options: CommandOptions,
    ) -> Result<ExitResult> {
        let CommandOptions { timeout, input, extra_files, .. } = options;
        let options = rt_process::Options {
            dir: Some(workspace.to_owned()),
            timeout,
            input,
            extra_files,
            ..Default::default()
        };
        rt_process::run(ctx, &command[0], &command[1..], options).await
    }
}

/// A launch whose application is this command and answers on a port of this process.
async fn served(command: &[&str], seed: &[&str]) -> (TcpListener, Launch) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().into();
    (listener, launch(command, port, seed))
}

fn launch(command: &[&str], port: i64, seed: &[&str]) -> Launch {
    Launch {
        command: strings(command),
        port,
        ready_seconds: 10,
        seed: strings(seed),
        accounts: vec![member()],
        browser: BROWSER.to_owned(),
        ..Default::default()
    }
}

/// Runs a side that cannot reach its browser, and checks that no test ran and whether the browser started.
async fn not_run(launch: &Launch, reason: SideReason) -> Side {
    let workspace = tempdir().unwrap();
    let tests = [test("s1", [go_to("/")]), test("s2", [go_to("/")])];
    let ctx = Ctx::background();
    let side = run_side(&ctx, &Host, workspace.path(), launch, None, &tests, SIDE_STEPS).await.unwrap();
    assert_eq!((side.ran, side.reason), (false, Some(reason)));
    assert_eq!(side.tests, [TestRun::not_run(TestReason::SideNotRun), TestRun::not_run(TestReason::SideNotRun)]);
    let started = workspace.path().join("browser.fd").exists();
    assert_eq!(started, reason == SideReason::BrowserFailed);
    side
}

#[tokio::test]
async fn only_the_seed_gets_the_accounts_once_the_application_answers() {
    #[derive(Debug, Deserialize, PartialEq)]
    struct Seeded {
        name: String,
        username: String,
        password: String,
    }

    let port = TcpSocket::new_v4().unwrap();
    port.set_reuseaddr(true).unwrap();
    port.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let number = port.local_addr().unwrap().port().into();
    // The application takes a second to start.
    let application = "env > app.env; ls /proc/$$/fd > app.fd; sleep 1; touch app.up; exec sleep 60";
    // The seed records what it received, its descriptors and whether the application already answers.
    let seed = format!(
        r#"printf %s "$MILO_UI_ACCOUNTS" > seed.json; ls /proc/$$/fd > seed.fd; (exec 9<>/dev/tcp/127.0.0.1/{number}) && touch seed.answered"#
    );
    let admin = account("admin", "admin@example.test", "admin-local-pass");
    let launch = Launch {
        accounts: vec![member(), admin.clone()],
        ..launch(&["bash", "-c", application], number, &["bash", "-c", &seed])
    };

    let workspace: TempDir = tempdir().unwrap();
    let file = |name: &str| workspace.path().join(name);
    let (commands, mut runner_commands) = std::io::pipe().unwrap();
    let (mut runner_replies, replies) = std::io::pipe().unwrap();
    runner_commands.write_all(b"hello").unwrap();
    let options = CommandOptions {
        timeout: Duration::from_secs(60),
        input: accounts_json(&launch.accounts),
        extra_files: vec![OwnedFd::from(commands), OwnedFd::from(replies)],
        ..Default::default()
    };
    let ctx = Ctx::background();
    let command = strings(&["bash", "-c", &script(&launch)]);
    let answering = async {
        while !file("app.up").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        port.listen(16).unwrap()
    };
    let (end, _listener) = tokio::join!(Host.command(&ctx, workspace.path(), &command, options), answering);
    let end = end.unwrap();
    assert_eq!((end.code, end.terminated), (Some(0), true), "{end:?}");

    let mut echoed = String::new();
    runner_replies.read_to_string(&mut echoed).unwrap();
    assert_eq!(echoed, "hello", "the browser reads from descriptor 3 and writes to 4");
    let read = |name: &str| fs::read_to_string(file(name)).unwrap();
    let holds_the_pipe = |name: &str| read(name).lines().any(|descriptor| ["3", "4"].contains(&descriptor));
    assert!(holds_the_pipe("browser.fd") && !holds_the_pipe("app.fd") && !holds_the_pipe("seed.fd"));

    let environment = read("app.env");
    assert!(!environment.contains("MILO_UI_ACCOUNTS"));
    for UiAccountValue { username, password, .. } in &launch.accounts {
        assert!(!environment.contains(username) && !environment.contains(password));
    }
    let seeded: Vec<Seeded> = jsjson::decode(read("seed.json").as_bytes()).unwrap();
    let expected =
        [admin, member()].map(|UiAccountValue { name, username, password }| Seeded { name, username, password });
    assert_eq!(seeded, expected);
    assert!(file("seed.answered").exists());
}

#[tokio::test]
async fn an_application_that_never_answers_ends_the_side_as_not_ready() {
    // The port is taken for the test's duration, yet nothing answers on it.
    let port = TcpSocket::new_v4().unwrap();
    port.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let number = port.local_addr().unwrap().port().into();
    let silent = Launch { ready_seconds: 2, ..launch(&["sleep", "60"], number, &[]) };
    let stubborn = r#"trap "" TERM; while :; do sleep 1; done"#;
    let stubborn = Launch { ready_seconds: 2, ..launch(&["bash", "-c", stubborn], number, &[]) };
    // One that exited is not waited for.
    let gone = Launch { ready_seconds: 600, ..launch(&["true"], number, &[]) };
    let not_ready = SideReason::NotReady;
    tokio::join!(not_run(&silent, not_ready), not_run(&stubborn, not_ready), not_run(&gone, not_ready));
}

#[tokio::test]
async fn a_seed_that_fails_ends_the_side_with_its_log_without_account_values() {
    let echo = r#"echo "seeding with $MILO_UI_ACCOUNTS"; exit 3"#;
    // The seed's JSON input escapes the quote and the backslash.
    for account in [member(), account("member", r#"m"e\m@example.test"#, r#"pa"ss\w0rd"#)] {
        let (_listener, launch) = served(&["sleep", "60"], &["bash", "-c", echo]).await;
        let launch = Launch { accounts: vec![account.clone()], ..launch };
        let side = not_run(&launch, SideReason::SeedFailed).await;
        for value in [&account.username, &account.password] {
            for form in account_value_forms(value) {
                assert!(!side.log.contains(&form), "{}", side.log);
            }
        }
        assert!(side.log.starts_with("seeding with ") && side.log.contains("[account:member.password]"));
    }
}

#[tokio::test]
async fn a_seed_past_its_time_ends_the_side() {
    let (_listener, launch) = served(&["sleep", "60"], &["sleep", "60"]).await;
    not_run(&Launch { seed_seconds: 1, ..launch }, SideReason::SeedTimedOut).await;
}

#[tokio::test]
async fn the_browser_starts_once_the_seed_ended_whatever_the_seed_left_running() {
    let (_listener, unseeded) = served(&["sleep", "60"], &[]).await;
    // What the seed leaves holds its output open for longer than the side may take to start.
    let (_other, seeded) = served(&["sleep", "60"], &["bash", "-c", "sleep 600 & echo seeded"]).await;
    let seeded = Launch { seed_seconds: 1, ..seeded };
    let failed = SideReason::BrowserFailed;
    let (_, seeded) = tokio::join!(not_run(&unseeded, failed), not_run(&seeded, failed));
    assert_eq!(seeded.log, "seeded\n");
}
