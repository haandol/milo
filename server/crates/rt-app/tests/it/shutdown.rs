//! How the process ends.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use cruntime::RuntimeError;
use futures::FutureExt;
use rt_app::{SESSION_HEADER, Service, close_on_signal, code_of, shut_down};
use serde_json::json;
use signal_hook::consts::SIGTERM;
use tokio::signal::unix::{SignalKind, signal};

use crate::support::{
    Fake, Harness, Round, SESSION, Work, assert_matches, control, json_of, ping, post, probe, serve,
};

#[tokio::test]
async fn the_service_closes_while_the_server_still_answers_and_then_nobody_is_served() {
    let address = Arc::new(OnceLock::new());
    let answered = Arc::<AtomicUsize>::default();
    let close = {
        let (address, answered) = (address.clone(), answered.clone());
        Box::new(move || {
            let (address, answered) = (address.clone(), answered.clone());
            async move {
                ping(*address.get().unwrap()).await.unwrap();
                answered.fetch_add(1, Ordering::SeqCst);
            }
            .boxed()
        })
    };
    let server = serve(Arc::new(Fake { close, ..Fake::default() }), None).await;
    address.set(server.address()).unwrap();
    let idle = tokio::net::TcpStream::connect(server.address()).await.unwrap();
    ping(server.address()).await.unwrap();
    assert!(shut_down(&server, Duration::from_secs(60)).await);
    assert_eq!(answered.load(Ordering::SeqCst), 1);
    assert!(ping(server.address()).await.is_err());
    // The connection that was open is closed.
    let mut byte = [0];
    let read = tokio::time::timeout(Duration::from_secs(20), idle.readable()).await;
    read.unwrap().unwrap();
    assert!(!matches!(idle.try_read(&mut byte), Ok(1..)));
}

#[tokio::test]
async fn a_shutdown_that_hangs_is_given_up() {
    let close = Box::new(|| std::future::pending().boxed());
    let server = serve(Arc::new(Fake { close, ..Fake::default() }), None).await;
    assert!(!shut_down(&server, Duration::from_millis(1)).await);
}

/// The runtime's job is cancelled and its output uploaded before the process ends.
#[tokio::test]
async fn a_signal_ends_the_work_and_then_the_server() {
    // The signal reaches the whole test process, which this keeps running.
    let _handled = signal(SignalKind::terminate()).unwrap();
    let runtime = Harness::start(Work::of(Round::Works)).await;
    runtime.start_job().await;
    runtime.running().await;
    let server = serve(runtime.runtime.clone(), None).await;
    let address = server.address();
    let closing = tokio::spawn(close_on_signal(server));
    ping(address).await.unwrap();
    assert!(!closing.is_finished());
    signal_hook::low_level::raise(SIGTERM).unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(20), closing).await;
    ended.unwrap().unwrap().unwrap();
    assert!(ping(address).await.is_err());
    assert_matches(&runtime.output(), json!({ "error": "cancelled", "terminated": true }));
    assert_matches(&runtime.status().await, json!({ "state": "cancelled", "upload": { "confirmed": true } }));
    let refused = post(runtime.server.address(), &probe(), &[(SESSION_HEADER, SESSION)]).await;
    assert_eq!(refused, (409, json!({ "version": 1, "error": "not_ready" })));
    // A second close has nothing left to do.
    runtime.runtime.close().await;
}

/// Nothing would cancel a job that a closing runtime took: the process would end in the middle of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_that_starts_while_the_runtime_closes_is_refused_or_cancelled() {
    for turn in 0..900 {
        let harness = Harness::start(Work::of(Round::Works)).await;
        let start = control(json_of(&harness.start));
        let starting = tokio::spawn(harness.runtime.clone().invoke(start, SESSION));
        let closing = tokio::spawn({
            let runtime = harness.runtime.clone();
            // The close comes at every moment of the start, whose own steps leave no other room for one.
            let moment = Instant::now() + Duration::from_micros(turn % 300);
            async move {
                while Instant::now() < moment {}
                runtime.close().await;
            }
        });
        closing.await.unwrap();
        match starting.await.unwrap() {
            Ok(_) => assert_matches(&harness.status().await, json!({ "state": "cancelled" })),
            Err(error) => assert_eq!(code_of(&error), Some(RuntimeError::NotReady)),
        }
    }
}
