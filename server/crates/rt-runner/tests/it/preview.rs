//! The captures of a declared preview.

use std::net::TcpListener;
use std::process::Command;
use std::sync::atomic::Ordering;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cruntime::{RuntimeWorkInput, RuntimeWorkScreenStatus};
use domain::Stage;
use rt_runner::{PREVIEW_OUTPUT, preview_script};
use serde_json::json;

use crate::harness::app_server::Reply;
use crate::harness::json::{assert_matches, typed};
use crate::harness::work::{REMAINING_MS, change, completed, file, work};
use crate::harness::{Clock, Harness, Setup, directory};

/// The directory of the stand-in `chromium`.
const BROWSER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/browser");

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfixture-image";

#[test]
fn the_script_waits_for_the_preview_captures_each_route_and_stops_the_preview() {
    let output = directory();
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let server =
        format!("require('http').createServer((request, answer) => answer.end('ok')).listen({port}, '127.0.0.1')");
    let command = ["bun", "-e", &server].map(str::to_owned);
    let routes = ["/", "/it's"].map(str::to_owned);
    let script = preview_script(&command, port.into(), &routes, 10, output.path().to_str().unwrap());
    let path = format!("{BROWSER}:{}", std::env::var("PATH").unwrap());
    assert!(Command::new("bash").args(["-c", &script]).env("PATH", path).status().unwrap().success());

    let captured = |index: usize| std::fs::read_to_string(output.path().join(format!("{index}.png")));
    let expected = |route: &str| format!("http://127.0.0.1:{port}{route}");
    for (index, route) in routes.iter().enumerate() {
        let capture = std::fs::read(output.path().join(format!("{index}.png"))).unwrap();
        assert!(capture.ends_with(expected(route).as_bytes()), "{:?}", captured(index));
    }
    assert_eq!(std::fs::read_dir(output.path()).unwrap().count(), routes.len());
    // The preview was stopped: its port is free again.
    TcpListener::bind(("127.0.0.1", port)).expect("the preview still holds its port");
}

/// A build of this profile that adds a document.
fn documented(work: &RuntimeWorkInput) -> Harness {
    documented_by(Setup::default(), work)
}

fn documented_by(setup: Setup, work: &RuntimeWorkInput) -> Harness {
    let harness = setup.build().observe(work);
    harness.host.on_turn(|_, turn| {
        turn.write("docs/new.md", "new\n");
        async { Ok(Reply { answer: change("Documented."), ..Reply::default() }) }
    });
    harness
}

#[tokio::test]
async fn the_base_and_the_candidate_are_captured_separately_and_a_failure_fails_no_round() {
    let mut work = work(Stage::Change, &[]);
    work.snapshot.files = vec![file("docs/guide.md", "guide\n")];
    work.run.profile.factory =
        typed(json!({"preview": {"command": ["serve"], "port": 4173, "routes": ["/", "/orders"]}}));
    let harness = documented(&work);
    harness.host.on_command(|host, _, command, _| {
        host.event(command.workspace.display().to_string());
        assert!(command.loopback && command.mounts.len() == 1);
        let output = command.mounted(PREVIEW_OUTPUT).unwrap();
        std::fs::write(output.join("0.png"), PNG).unwrap();
        // The base's second route is too large.
        let is_candidate = command.workspace.join("docs/new.md").exists();
        let padding = vec![1; if is_candidate { 0 } else { 1_100_000 }];
        std::fs::write(output.join("1.png"), [PNG, &padding].concat()).unwrap();
        async { Ok(completed("")) }
    });
    let result = harness.perform(&work).await;
    assert_eq!(result.interrupted, None);
    let image = STANDARD.encode(PNG);
    assert_matches(
        &result.screens,
        json!([
            {"side": "base", "route": "/", "status": "captured", "png": image},
            {"side": "base", "route": "/orders", "status": "failed"},
            {"side": "candidate", "route": "/", "status": "captured", "png": image},
            {"side": "candidate", "route": "/orders", "status": "captured", "png": image},
        ]),
    );
    assert!(result.screens.unwrap()[1].reason.as_ref().unwrap().contains("size"));
    let [base, candidate] = &harness.host.events()[..] else { panic!("each side is captured once") };
    assert_ne!(base, candidate);
}

#[tokio::test]
async fn captures_take_their_time_from_their_round_and_start_no_other() {
    for (base_ends, left_for_the_candidate) in [(REMAINING_MS - 5_000.0, Some(5)), (REMAINING_MS, None)] {
        let mut work = work(Stage::Change, &[]);
        work.run.profile.factory = typed(json!({"preview": {"command": ["serve"], "port": 4173, "routes": ["/"]}}));
        let clock = Clock::default();
        let harness = documented_by(Setup { clock: Some(clock.clone()), ..Setup::default() }, &work);
        harness.host.on_command(move |_, _, command, _| {
            std::fs::write(command.mounted(PREVIEW_OUTPUT).unwrap().join("0.png"), PNG).unwrap();
            clock.set(base_ends);
            async { Ok(completed("")) }
        });
        let result = harness.perform(&work).await;
        let candidate = harness.host.commands().get(1).map(|command| command.timeout.as_secs());
        assert_eq!(candidate, left_for_the_candidate);
        let candidate = if candidate.is_some() { "captured" } else { "failed" };
        assert_matches(
            &result.screens,
            json!([{"status": "captured"}, {"side": "candidate", "status": candidate}]),
        );
        // One round and one turn of the model, whose change stands however the captures ended.
        assert_eq!((harness.started.load(Ordering::Relaxed), harness.host.sessions().len()), (1, 1));
        assert_eq!((result.interrupted, result.candidate.changes.unwrap().len()), (None, 1));
    }
}

#[tokio::test]
async fn a_capture_that_is_no_file_of_the_preview_is_not_read() {
    let mut work = work(Stage::Change, &[]);
    work.snapshot.files = vec![file("docs/guide.md", "guide\n")];
    work.run.profile.factory =
        typed(json!({"preview": {"command": ["serve"], "port": 4173, "routes": ["/", "/orders", "/users"]}}));
    let harness = documented(&work);
    let outside = tempfile::tempdir().unwrap();
    let image = outside.path().join("image.png");
    std::fs::write(&image, PNG).unwrap();
    harness.host.on_command(move |_, _, command, _| {
        let output = command.mounted(PREVIEW_OUTPUT).unwrap();
        std::os::unix::fs::symlink(&image, output.join("0.png")).unwrap();
        // Nobody writes to the pipe: whoever opens it as a file waits for ever.
        let made = Command::new("mkfifo").arg(output.join("1.png")).status().unwrap();
        assert!(made.success());
        std::fs::create_dir(output.join("2.png")).unwrap();
        async { Ok(completed("")) }
    });
    let result = harness.perform(&work).await;
    assert_eq!(result.interrupted, None);
    let screens = result.screens.unwrap();
    assert_eq!(screens.len(), 6);
    assert!(screens.iter().all(|screen| screen.status == RuntimeWorkScreenStatus::Failed && screen.png.is_none()));
}

#[tokio::test]
async fn nothing_is_captured_without_a_declared_preview() {
    let work = work(Stage::Change, &[]);
    let harness = documented(&work);
    assert_eq!(harness.perform(&work).await.screens, None);
    assert!(harness.host.commands().is_empty());
}
