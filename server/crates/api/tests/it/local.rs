use std::process::Stdio;
use std::time::Duration;

use apitest::Installation;
use http::Request;
use httpc::{Client, HttpClient, Options};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

use crate::API;

const LIMIT: Duration = Duration::from_secs(60);

#[tokio::test]
async fn a_local_server_answers_until_it_is_stopped() {
    let Some(installation) = Installation::create().await else { return };
    let mut server = installation.program(API);
    server.args(["--listen", "127.0.0.1:0"]).stderr(Stdio::piped()).kill_on_drop(true);
    let mut server = server.spawn().unwrap();
    let mut log = BufReader::new(server.stderr.take().unwrap()).lines();
    let line = timeout(LIMIT, log.next_line()).await.unwrap().unwrap().unwrap();
    let told = jsjson::parse(&line).unwrap();
    let told = told.as_object().unwrap();
    assert_eq!(told.text("msg"), "milo_api_listening", "{line}");
    let address = told.text("address");

    let request = Request::get(format!("http://{address}/health")).body(bytes::Bytes::new()).unwrap();
    let client = HttpClient::new(Options { environment_proxies: false, gzip: false });
    let answer = client.send(request).await.unwrap();
    assert_eq!(answer.status(), 200);

    let stop = format!("kill -TERM {}", server.id().unwrap());
    assert!(Command::new("/bin/sh").args(["-c", &stop]).status().await.unwrap().success());
    assert_eq!(timeout(LIMIT, server.wait()).await.unwrap().unwrap().code(), Some(0));
    assert_eq!(log.next_line().await.unwrap(), None);
}

/// The cause may hold a detail of the environment, so the log only says that the start failed.
#[tokio::test]
async fn a_server_that_cannot_start_ends() {
    let Some(installation) = Installation::create().await else { return };
    let public = installation.program(API).args(["--listen", "0.0.0.0:0"]).output().await.unwrap();
    let unset = Command::new(API).env_clear().env("MILO_DATA_DIR", "/nowhere").output().await.unwrap();
    for ended in [public, unset] {
        let log = String::from_utf8(ended.stderr).unwrap();
        assert_eq!(ended.status.code(), Some(1), "{log}");
        assert!(log.ends_with("\"msg\":\"milo_api_start_failed\"}\n") && log.lines().count() == 1, "{log}");
    }
    let refused = Command::new(API).env_clear().arg("serve").output().await.unwrap();
    assert_eq!(refused.status.code(), Some(2));
    assert_eq!(String::from_utf8(refused.stderr).unwrap(), "usage: api [--listen <address>]\n");
}
