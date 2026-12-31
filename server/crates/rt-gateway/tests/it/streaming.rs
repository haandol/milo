//! How an answer reaches its client: as it arrives, as slowly as the client reads, and never complete when it is not.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use ctx::{Canceled, Ctx};
use futures::{StreamExt, stream};
use http::{Response, StatusCode};
use httpc::{Body, Error};
use rt_gateway::{Backend, Gateway};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::support::{Answering, EVENTS, REQUEST, answer, event_stream, in_chunks, post, post_to, start};

const MIB: usize = 1024 * 1024;

/// A connection to the gateway on which this text was sent.
async fn send(gateway: &Gateway, text: &str) -> TcpStream {
    let address = gateway.base_url().trim_start_matches("http://").trim_end_matches("/v1");
    let mut client = TcpStream::connect(address).await.unwrap();
    client.write_all(text.as_bytes()).await.unwrap();
    client
}

/// A connection on which a request was sent.
async fn request(gateway: &Gateway) -> TcpStream {
    let head = format!("POST /v1/responses HTTP/1.1\r\nHost: gateway\r\nContent-Length: {}", REQUEST.len());
    send(gateway, &format!("{head}\r\n\r\n{REQUEST}")).await
}

/// Everything the gateway sends until it closes the connection.
async fn received(mut client: TcpStream) -> String {
    let mut received = Vec::new();
    client.read_to_end(&mut received).await.unwrap();
    String::from_utf8(received).unwrap()
}

/// Reads until `text` has arrived.
async fn wait_for(client: &mut TcpStream, text: &str) {
    let mut received = Vec::new();
    while !received.windows(text.len()).any(|window| window == text.as_bytes()) {
        assert_ne!(client.read_buf(&mut received).await.unwrap(), 0, "{}", String::from_utf8_lossy(&received));
    }
}

/// Whether each recorded call failed.
fn failures(gateway: &Gateway) -> Vec<bool> {
    gateway.calls().iter().map(|call| call.failed).collect()
}

/// An answer that sends `first` and then nothing more. The receiver ends when the answer is dropped.
fn unfinished(first: &'static str) -> (Response<Body>, mpsc::Receiver<Infallible>) {
    let (held, dropped) = mpsc::channel(1);
    let rest = stream::poll_fn(move |_| {
        let _ = &held;
        std::task::Poll::Pending
    });
    (event_stream(stream::iter([Ok(Bytes::from(first))]).chain(rest)), dropped)
}

#[tokio::test]
async fn an_answer_that_breaks_off_breaks_the_connection_after_what_arrived_before() {
    let gateway = start(Answering(|_| {
        let (first, second) = EVENTS[..120].split_at(60);
        let parts = [Ok(first.into()), Ok(second.into()), Err(Error::unanswered(base::err!("provider detail")))];
        Ok(event_stream(stream::iter(parts)))
    }))
    .await;
    let received = received(request(&gateway).await).await;
    let (head, body) = received.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n") && head.contains("transfer-encoding: chunked"), "{head}");
    assert_eq!(body, format!("3C\r\n{}\r\n3C\r\n{}\r\n", &EVENTS[..60], &EVENTS[60..120]));
    assert_eq!(failures(&gateway), [true]);
    // A client of HTTP sees that the answer is not whole.
    assert!(post_to(&gateway, "/responses", REQUEST).await.into_body().read_all(MIB).await.is_err());
}

#[tokio::test]
async fn an_answer_that_is_complete_says_so() {
    let gateway = start(Answering(|_| Ok(in_chunks(EVENTS, EVENTS.len())))).await;
    let received = received(request(&gateway).await).await;
    assert!(received.ends_with(&format!("\r\n\r\n{:X}\r\n{EVENTS}\r\n0\r\n\r\n", EVENTS.len())), "{received}");
    assert_eq!(failures(&gateway), [false]);
}

#[tokio::test]
async fn an_answer_past_the_limit_is_cut_off_as_broken() {
    for (chunks, is_whole) in [(32, true), (33, false)] {
        let gateway = start(Answering(move |_| {
            Ok(event_stream(stream::iter((0..chunks).map(|_| Ok(Bytes::from(vec![b'x'; MIB]))))))
        }))
        .await;
        let body = post_to(&gateway, "/responses", REQUEST).await.into_body();
        assert_eq!(body.read_all(64 * MIB).await.is_ok(), is_whole, "{chunks} MiB");
        assert_eq!(gateway.calls().len(), 1);
    }
}

#[tokio::test]
async fn an_answer_is_read_from_the_provider_only_as_fast_as_the_client_takes_it() {
    let given = Arc::new(AtomicUsize::new(0));
    let counted = given.clone();
    let gateway = start(Answering(move |_| {
        let counted = counted.clone();
        Ok(event_stream(stream::iter((0..32).map(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
            Ok(Bytes::from(vec![b'x'; MIB]))
        }))))
    }))
    .await;
    let body = post_to(&gateway, "/responses", REQUEST).await.into_body();
    // The gateway goes on as far as it can while the client reads nothing.
    for _ in 0..10_000 {
        tokio::task::yield_now().await;
    }
    let ahead = given.load(Ordering::Relaxed);
    assert!((1..24).contains(&ahead), "{ahead} MiB were read for a client that reads none");
    assert_eq!(body.read_all(64 * MIB).await.unwrap().len(), 32 * MIB);
    assert_eq!(given.load(Ordering::Relaxed), 32);
}

#[tokio::test]
async fn a_client_that_goes_away_ends_the_answer_of_the_provider() {
    let (answered, mut dropped) = unfinished("data: 1\n\n");
    let answers = std::sync::Mutex::new(vec![in_chunks(EVENTS, 64), answered]);
    let gateway = start(Answering(move |_| Ok(answers.lock().unwrap().pop().unwrap()))).await;
    let mut client = request(&gateway).await;
    // What the provider sent arrives although nothing follows it.
    wait_for(&mut client, "data: 1\n\n").await;
    drop(client);
    assert!(dropped.recv().await.is_none());
    // The gateway serves the next one.
    assert_eq!(post(&gateway, REQUEST).await.0, StatusCode::OK);
    gateway.close().await;
    assert_eq!(failures(&gateway), [true, false]);
}

/// A backend that never answers and says how its requests ended.
struct Silent(mpsc::UnboundedSender<Option<base::Error>>);

#[async_trait]
impl Backend for Silent {
    async fn probe(&self, _: &Ctx) -> base::Result<()> {
        Ok(())
    }

    async fn respond(&self, ctx: &Ctx, _: Bytes) -> base::Result<Response<Body>> {
        self.0.send(None).unwrap();
        let ended = ctx.done().await;
        self.0.send(Some(ended.clone())).unwrap();
        Err(ended)
    }
}

#[tokio::test]
async fn a_client_that_goes_away_cancels_a_request_without_an_answer() {
    let (sender, mut requests) = mpsc::unbounded_channel();
    let gateway = start(Silent(sender)).await;
    let client = request(&gateway).await;
    assert!(requests.recv().await.unwrap().is_none());
    drop(client);
    assert!(requests.recv().await.unwrap().unwrap().is(&Canceled));
    gateway.close().await;
    assert_eq!(failures(&gateway), [true]);
}

#[tokio::test]
async fn closing_breaks_the_answers_and_waits_until_their_calls_are_recorded() {
    let (answered, _dropped) = unfinished("data: 1\n\n");
    let answered = std::sync::Mutex::new(Some(answered));
    let gateway = start(Answering(move |_| Ok(answered.lock().unwrap().take().unwrap()))).await;
    let mut client = request(&gateway).await;
    wait_for(&mut client, "data: 1\n\n").await;
    gateway.close().await;
    assert_eq!(failures(&gateway), [true]);
    assert_eq!(received(client).await, "");
    let address = gateway.base_url().trim_start_matches("http://").trim_end_matches("/v1");
    assert!(TcpStream::connect(address).await.is_err());
    gateway.close().await;
}

#[tokio::test]
async fn the_end_of_the_work_breaks_its_answers() {
    let (answered, _dropped) = unfinished("data: 1\n\n");
    let answered = std::sync::Mutex::new(Some(answered));
    let (ctx, work) = Ctx::background().with_cancel();
    let backend = Answering(move |_| Ok(answered.lock().unwrap().take().unwrap()));
    let gateway = Gateway::start(&ctx, "fixture-model", Arc::new(backend)).await.unwrap();
    let mut client = request(&gateway).await;
    wait_for(&mut client, "data: 1\n\n").await;
    work.cancel();
    assert_eq!(received(client).await, "");
    assert_eq!(failures(&gateway), [true]);
}

#[tokio::test]
async fn a_request_that_panics_ends_alone_and_without_an_answer() {
    let count = AtomicUsize::new(0);
    let gateway = start(Answering(move |_| {
        assert_ne!(count.fetch_add(1, Ordering::Relaxed), 0, "the first request of this test panics");
        Ok(answer("application/json", "{}"))
    }))
    .await;
    assert_eq!(received(request(&gateway).await).await, "");
    assert_eq!(post(&gateway, REQUEST).await, (StatusCode::OK, "{}".into()));
    assert_eq!(failures(&gateway), [true, false]);
}

#[tokio::test]
async fn a_request_whose_body_does_not_arrive_in_time_is_refused() {
    let gateway = start(Answering(|_| panic!("it was forwarded"))).await;
    let head =
        "POST /v1/responses HTTP/1.1\r\nHost: gateway\r\nContent-Length: 100\r\nExpect: 100-continue\r\n\r\n";
    let mut client = send(&gateway, head).await;
    // From here on the gateway waits for the body, and only its time limit ends that.
    wait_for(&mut client, "HTTP/1.1 100 Continue\r\n\r\n").await;
    let began = tokio::time::Instant::now();
    tokio::time::pause();
    let received = received(client).await;
    assert!(received.starts_with("HTTP/1.1 502 "), "{received}");
    assert!((29..=30).contains(&began.elapsed().as_secs()), "{:?}", began.elapsed());
}

#[tokio::test]
async fn a_head_that_grows_too_large_is_refused() {
    let gateway = start(Answering(|_| panic!("it was forwarded"))).await;
    // The last byte the gateway reads is the last one sent: a connection closed with bytes left unread may be reset
    // before its answer is read.
    let head = format!("{:x<1$}", "POST /v1/responses HTTP/1.1\r\nHost: gateway\r\nX-Header: ", 16 * 1024);
    let received = received(send(&gateway, &head).await).await;
    assert!(received.starts_with("HTTP/1.1 431 "), "{received}");
}

#[tokio::test]
async fn a_head_that_does_not_arrive_in_time_ends_the_connection() {
    let gateway = start(Answering(|_| panic!("it was forwarded"))).await;
    let mut client = send(&gateway, "POST /v1/responses HTTP/1.1\r\nHost: ").await;
    let began = tokio::time::Instant::now();
    tokio::time::pause();
    let mut received = Vec::new();
    // Whether it ends as closed or as reset depends on whether the gateway had read what was sent.
    let _ = client.read_to_end(&mut received).await;
    assert_eq!(String::from_utf8_lossy(&received), "");
    assert!((9..=10).contains(&began.elapsed().as_secs()), "{:?}", began.elapsed());
}
