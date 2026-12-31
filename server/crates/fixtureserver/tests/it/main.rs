//! The program as it is started: a process of its own that a test talks to over its port and its signals.

testmods::dir!("tests/it");

use std::net::TcpListener;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use bytes::Bytes;
use httpc::{Client, HttpClient};
use rustix::process::{Pid, Signal, kill_process};
use storetest::Table;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

use database::Database;

/// How long a program may take that has nothing to wait for.
const SOON: Duration = Duration::from_secs(60);

/// The program, with nothing of this process's environment but where its test DynamoDB is.
fn program(arguments: &[&str], endpoint: &str) -> Command {
    let mut program = Command::new(env!("CARGO_BIN_EXE_fixtureserver"));
    program.args(arguments).env_clear().env("MILO_TEST_DYNAMODB_ENDPOINT", endpoint).kill_on_drop(true);
    program.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    program
}

/// How a program that ends by itself ended, and what it wrote to the standard error.
async fn ended(arguments: &[&str], endpoint: &str) -> (Option<i32>, String) {
    let ended = timeout(SOON, program(arguments, endpoint).output()).await.expect("an end").unwrap();
    (ended.status.code(), String::from_utf8(ended.stderr).unwrap())
}

/// The status and the body of the answer to a GET.
async fn read(url: &str) -> (u16, Bytes) {
    let client = HttpClient::new(httpc::Options { environment_proxies: false, gzip: false });
    let answer = client.send(http::Request::get(url).body(Bytes::new()).unwrap()).await.unwrap();
    (answer.status().as_u16(), answer.into_body().read_all(1 << 20).await.unwrap())
}

#[tokio::test]
async fn it_serves_on_loopback_until_it_is_stopped_and_deletes_its_table() {
    if Table::named().await.is_none() {
        return;
    }
    let database = Database::start().await;
    let mut server = program(&["-port", "0"], &database.url).spawn().unwrap();
    let mut output = BufReader::new(server.stdout.take().unwrap()).lines();
    let ready = timeout(SOON, output.next_line()).await.expect("a server").unwrap().unwrap();
    let port = ready.strip_prefix("Milo fixture server listening on ");
    let port = port.and_then(|rest| rest.strip_suffix(" (DynamoDB Local; provider and model substitutes)"));
    let port: u16 = port.unwrap_or_else(|| panic!("{ready}")).parse().unwrap();
    let health = read(&format!("http://127.0.0.1:{port}/health")).await;
    assert_eq!(health, (200, Bytes::from_static(b"{\"ready\":true}")));

    let name = database.table("CreateTable").expect("a table of its own");
    assert_eq!(database.table("DeleteTable"), None);
    assert!(database.has(&name).await);
    let id = Pid::from_raw(server.id().unwrap().try_into().unwrap()).unwrap();
    kill_process(id, Signal::TERM).unwrap();
    let status: ExitStatus = timeout(SOON, server.wait()).await.expect("an end").unwrap();
    let mut errors = String::new();
    server.stderr.take().unwrap().read_to_string(&mut errors).await.unwrap();
    assert_eq!((status.code(), &*errors), (Some(0), ""));
    assert!(!database.has(&name).await);
}

/// A fixture that cannot do what it is asked for leaves no table behind.
#[tokio::test]
async fn a_failure_ends_it_with_its_reason_and_without_its_table() {
    if Table::named().await.is_none() {
        return;
    }
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    let mut failures = vec![(["-port", &port], "")];
    let flow =
        if cfg!(target_os = "linux") { "no flow is named \"none\"" } else { "runs in the Code Runtime image" };
    failures.push((["-flow", "none"], flow));
    for (arguments, reason) in failures {
        let database = Database::start().await;
        let (code, said) = ended(&arguments, &database.url).await;
        assert_eq!(code, Some(1), "{arguments:?}");
        assert!(said.starts_with("fixture: ") && said.contains(reason), "{said}");
        let name = database.table("CreateTable").expect("a table of its own");
        assert!(!database.has(&name).await, "{arguments:?}");
    }
}

#[tokio::test]
async fn what_it_does_not_know_and_an_account_are_refused_before_anything_is_made() {
    let usage = "usage: fixtureserver [-port <port>] [-flow <name> | -flow all]\n";
    for arguments in
        [&["-port"][..], &["-port", "x"], &["-port", "70000"], &["-help"], &["serve"], &["-ports", "1"]]
    {
        assert_eq!(ended(arguments, "http://127.0.0.1:9").await, (Some(2), usage.to_owned()), "{arguments:?}");
    }
    let refused = ended(&["--port=0"], "https://dynamodb.us-east-1.amazonaws.com").await;
    assert_eq!(refused, (Some(1), "fixture: the fixture accepts a loopback test DynamoDB only\n".to_owned()));
}
