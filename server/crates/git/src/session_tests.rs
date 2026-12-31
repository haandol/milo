use std::fs;
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use base::Result;
use bytes::Bytes;
use connectors::source::{Credential, PublishInput};
use cstore::{EChangeEncoding, FileChange, Provider, SourceConnection};
use ctx::Ctx;
use domain::{Code, code_of};
use httpc::testing::Server;
use tokio::io::AsyncWriteExt;

use crate::Repository;
use crate::command::Git;
use crate::gittest::{Remote, git, try_git};
use crate::session::{Deepening, Session, Wanted};

const FILES: &[(&str, &str)] = &[("a.txt", "original A\n"), ("b.txt", "original B\n")];

fn connection() -> SourceConnection {
    SourceConnection::new(Provider::Github)
}

fn credential() -> Credential {
    Credential { token: "fixture-only".into(), username: None }
}

fn publication(branch: &str, base: &str, head: Option<&str>, content: &str) -> PublishInput {
    let change = FileChange {
        path: "a.txt".into(),
        content: Some(content.into()),
        ..FileChange::new(EChangeEncoding::Utf8)
    };
    PublishInput {
        task_id: "fixture".into(),
        branch: branch.into(),
        base_sha: base.into(),
        expected_head: head.map(Into::into),
        changes: vec![change],
        ..PublishInput::default()
    }
}

async fn publish(repository: &Repository, input: &PublishInput) -> Result<String> {
    let allowed = |_: Ctx| async { Ok(()) };
    repository.publish(&Ctx::background(), &connection(), &credential(), input, &allowed).await
}

/// Lands `count` changes on the remote's `main` and answers the last commit.
fn land(remote: &Remote, count: usize) -> String {
    (0..count).fold(String::new(), |_, i| remote.land("upstream.txt", &format!("upstream {i}\n")))
}

/// The commit and its parents.
fn with_parents(remote: &Remote, commit: &str) -> String {
    git(&remote.path, &["rev-list", "--parents", "-n", "1", commit])
}

async fn commits(session: &Session<'_>) -> String {
    session.text(&["rev-list", "--count", "--all"]).await.unwrap()
}

#[tokio::test]
async fn a_snapshot_fetches_only_its_commit_even_far_below_the_branch() {
    let remote = Remote::new(FILES);
    let old = remote.base.as_str();
    land(&remote, 2);
    let repository = Repository::at(&remote.url);
    let (ctx, credential) = (Ctx::background(), credential());

    let session = repository.open(&ctx, &connection(), &credential, Wanted::Commit(old)).await.unwrap();
    assert!(session.shallow, "the snapshot cloned all history");
    assert_eq!(commits(&session).await, "1");
    assert_eq!(fs::read_to_string(session.dir.join("shallow")).unwrap().trim(), old);
    let dir = session.dir.clone();
    let mode = dir.parent().unwrap().metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700, "another user of the machine may read the clone");
    session.close().await;
    assert!(!dir.exists() && !dir.parent().unwrap().exists());

    let listed = repository.snapshot(&ctx, &connection(), &credential, old).await.unwrap();
    assert_eq!(listed.sha, old);
    let files: Vec<_> = listed.files.iter().map(|file| (file.path.as_str(), file.content.as_deref())).collect();
    assert_eq!(files, [("a.txt", Some("original A\n")), ("b.txt", Some("original B\n"))]);
}

#[tokio::test]
async fn whether_the_base_moved_is_answered_below_the_history_fetched_first() {
    let remote = Remote::new(FILES);
    let mut repository = Repository::at(&remote.url);
    let first_depth = 4;
    let below = first_depth + 2;
    repository.deepening = Deepening { first: first_depth, ..Deepening::default() };
    let first =
        publish(&repository, &publication("milo/test", &remote.base, None, "first task A\n")).await.unwrap();
    let moved = land(&remote, below);
    let input = publication("milo/test", &moved, Some(&first), "second task A\n");
    let second = publish(&repository, &input).await.unwrap();
    assert_eq!(with_parents(&remote, &second), format!("{second} {first} {moved}"));

    // People add commits on the branch; the base stays in its history.
    let human = (0..below).fold(second.clone(), |head, i| remote.human_commit(&head, &format!("Human {i}")));
    git(&remote.path, &["update-ref", "refs/heads/milo/test", &human, &second]);
    let input = publication("milo/test", &moved, Some(&human), "third task A\n");
    let third = publish(&repository, &input).await.unwrap();
    assert_eq!(with_parents(&remote, &third), format!("{third} {human}"));
    let upstream = git(&remote.path, &["show", &format!("{third}:upstream.txt")]);
    assert_eq!(upstream, format!("upstream {}", below - 1));
}

#[tokio::test]
async fn all_history_is_fetched_past_the_largest_deepening() {
    let remote = Remote::new(FILES);
    let mut repository = Repository::at(&remote.url);
    repository.deepening = Deepening { first: 2, factor: 2, most: 3 };
    let first =
        publish(&repository, &publication("milo/test", &remote.base, None, "first task A\n")).await.unwrap();
    let moved = land(&remote, 5);

    let (ctx, credential) = (Ctx::background(), credential());
    let wanted = Wanted::Publication { branch: "milo/test", base: &moved };
    let mut session = repository.open(&ctx, &connection(), &credential, wanted).await.unwrap();
    assert!(session.behind(&moved, &first).await.unwrap());
    assert!(!session.shallow && !session.dir.join("shallow").exists(), "the history is still shallow");
    session.close().await;

    let input = publication("milo/test", &moved, Some(&first), "second task A\n");
    let second = publish(&repository, &input).await.unwrap();
    assert_eq!(with_parents(&remote, &second), format!("{second} {first} {moved}"));
    let input = PublishInput { expected_head: Some(second.clone()), ..input };
    assert_eq!(publish(&repository, &input).await.unwrap(), second);
}

/// Serves the directory's repositories through `git http-backend` without the version of the protocol a request asks for:
/// so the server speaks version 0 and, as no configuration allows it, does not send a commit that no branch points to.
async fn smart_http(root: &Path) -> Server {
    let root = root.to_owned();
    Server::start(move |request: http::Request<Bytes>| {
        let root = root.clone();
        async move { Ok(answered_by_backend(&root, request).await.expect("an answer")) }
    })
    .await
}

async fn answered_by_backend(root: &Path, request: http::Request<Bytes>) -> Result<http::Response<httpc::Body>> {
    let (head, body) = request.into_parts();
    let header = |name: &str| head.headers.get(name).map_or("", |value| value.to_str().expect("a text"));
    let mut backend = tokio::process::Command::new("git")
        .arg("http-backend")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", head.method.as_str())
        .env("PATH_INFO", head.uri.path())
        .env("QUERY_STRING", head.uri.query().unwrap_or_default())
        .env("CONTENT_TYPE", header("content-type"))
        .env("CONTENT_LENGTH", body.len().to_string())
        .env("HTTP_CONTENT_ENCODING", header("content-encoding"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = backend.stdin.take().expect("a pipe");
    let feed = async move { stdin.write_all(&body).await };
    let (_, answer) = tokio::join!(feed, backend.wait_with_output());
    let answer = answer?.stdout;
    let end = answer.windows(4).position(|bytes| bytes == b"\r\n\r\n").expect("the end of the headers");
    let mut response = http::Response::builder();
    for line in std::str::from_utf8(&answer[..end])?.split("\r\n") {
        let (name, value) = line.split_once(": ").expect("a header");
        response = match name {
            "Status" => response.status(&value[..3]),
            _ => response.header(name, value),
        };
    }
    Ok(response.body(Bytes::copy_from_slice(&answer[end + 4..]).into())?)
}

// The server answers on a thread of its own while the test waits for git.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_refuses_to_send_a_commit_gets_the_full_clone_and_the_same_results() {
    let remote = Remote::new(FILES);
    let old = remote.base.as_str();
    land(&remote, 2);
    git(&remote.path, &["config", "http.receivepack", "true"]);
    let server = smart_http(remote.root()).await;
    let refusing = format!("{}/remote.git", server.url());
    let probe = tempfile::tempdir().unwrap();
    git(probe.path(), &["init", "--bare", "--quiet"]);
    assert!(try_git(probe.path(), &["ls-remote", &refusing]).is_some_and(|refs| refs.contains("refs/heads/main")));
    let fetched = try_git(probe.path(), &["-c", "protocol.version=2", "fetch", "--depth=1", &refusing, old]);
    assert_eq!(fetched, None, "the fixture server sent a commit no branch points to");

    let (ctx, credential) = (Ctx::background(), credential());
    let (serving, refusing) = (Repository::at(&remote.url), Repository::at(refusing));
    let session = refusing.open(&ctx, &connection(), &credential, Wanted::Commit(old)).await.unwrap();
    assert!(!session.shallow, "the refused fetch was used");
    assert_eq!(commits(&session).await, "3");
    session.close().await;
    let cloned = refusing.snapshot(&ctx, &connection(), &credential, old).await.unwrap();
    assert_eq!(cloned, serving.snapshot(&ctx, &connection(), &credential, old).await.unwrap());

    // The same publication over the old base through each server: the same tree, parents, author and message.
    let fetched = publish(&serving, &publication("milo/fetched", old, None, "task A\n")).await.unwrap();
    let cloned = publish(&refusing, &publication("milo/cloned", old, None, "task A\n")).await.unwrap();
    assert_eq!(remote.head("milo/fetched").as_ref(), Some(&fetched));
    assert_eq!(remote.head("milo/cloned").as_ref(), Some(&cloned));
    let describe =
        |commit: &str| git(&remote.path, &["log", "-1", "--format=%T %P %an <%ae> %cn <%ce> %B", commit]);
    assert_eq!(describe(&cloned), describe(&fetched));

    // A commit that does not exist is not there after the full clone either.
    let missing = refusing.snapshot(&ctx, &connection(), &credential, &"e".repeat(40)).await;
    assert_eq!(code_of(&missing.unwrap_err()), Code::ProviderUnavailable);
}

/// A loopback port that counts its connections and hands each to `handle` on a thread of its own.
fn listener(handle: fn(TcpStream)) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("git://{}/remote.git", listener.local_addr().unwrap());
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = attempts.clone();
    // It ends with the tests' process.
    thread::spawn(move || {
        for connection in listener.incoming().map_while(std::result::Result::ok) {
            counted.fetch_add(1, Ordering::SeqCst);
            thread::spawn(move || handle(connection));
        }
    });
    (url, attempts)
}

/// Snapshots and publishes at a remote that fails, each of which it is asked for once.
async fn is_tried_once(url: &str, attempts: &AtomicUsize) {
    let mut repository = Repository::at(url);
    // Only the remote that stalls waits for it: long enough for git to connect also on a busy machine.
    repository.git = Git { timeout: Duration::from_secs(8), ..Git::default() };
    let sha = "1".repeat(40);
    let snapshot = repository.snapshot(&Ctx::background(), &connection(), &credential(), &sha).await;
    assert_eq!(code_of(&snapshot.unwrap_err()), Code::ProviderUnavailable, "{url}");
    assert_eq!(attempts.swap(0, Ordering::SeqCst), 1, "{url}");

    let unasked = |_: Ctx| async { panic!("nothing was built to push") };
    let input = publication("milo/test", &sha, None, "A\n");
    let published = repository.publish(&Ctx::background(), &connection(), &credential(), &input, &unasked).await;
    assert_eq!(code_of(&published.unwrap_err()), Code::ProviderUnavailable, "{url}");
    assert_eq!(attempts.swap(0, Ordering::SeqCst), 1, "{url}");
}

#[tokio::test]
async fn a_remote_that_stalls_hangs_up_or_denies_the_credential_is_tried_once() {
    // A stalled connection is open until git closes it.
    let (stalls, stalled) = listener(|connection| {
        let _ = std::io::copy(&mut &connection, &mut std::io::sink());
    });
    let (hangs_up, hung_up) = listener(drop);
    let denied = Arc::new(AtomicUsize::new(0));
    let requests = denied.clone();
    let denies = Server::start(move |_: http::Request<Bytes>| {
        requests.fetch_add(1, Ordering::SeqCst);
        async {
            let answer =
                http::Response::builder().status(401).header("WWW-Authenticate", r#"Basic realm="fixture""#);
            Ok(answer.body(httpc::Body::empty()).expect("an answer"))
        }
    })
    .await;
    let denies = format!("{}/remote.git", denies.url());
    tokio::join!(
        is_tried_once(&stalls, &stalled),
        is_tried_once(&hangs_up, &hung_up),
        is_tried_once(&denies, &denied),
    );
}
