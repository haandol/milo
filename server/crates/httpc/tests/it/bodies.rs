use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use futures::stream;
use http::{Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::StreamBody;
use httpc::testing::Server;
use httpc::{Body, Client, HttpClient, Options, ReadError};

fn zip(text: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(text).unwrap();
    encoder.finish().unwrap()
}

fn chunks(parts: Vec<base::Result<Bytes>>) -> Body {
    Body::new(StreamBody::new(stream::iter(
        parts.into_iter().map(|part| part.map(Frame::data).map_err(base::Error::into_std)),
    )))
}

#[tokio::test]
async fn reads_at_most_the_limit() {
    let body = || chunks(vec![Ok("abc".into()), Ok(Bytes::new()), Ok("def".into())]);
    assert_eq!(body().read_all(6).await.unwrap(), "abcdef");
    assert!(matches!(body().read_all(5).await, Err(ReadError::TooLarge)));
    assert_eq!(Body::empty().read_all(0).await.unwrap(), "");
}

#[tokio::test]
async fn tells_a_broken_body_from_a_large_one() {
    let broken = chunks(vec![Ok("abc".into()), Err(base::err!("reset"))]);
    assert!(matches!(broken.read_all(10).await, Err(ReadError::Broken(_))));
    let large = chunks(vec![Ok("abc".into()), Err(base::err!("reset"))]);
    assert!(matches!(large.read_all(2).await, Err(ReadError::TooLarge)));
}

/// Answers `encoded` as gzip and what a client that asks for gzip reads of it.
async fn unzipped(encoded: Vec<u8>) -> Result<Bytes, ReadError> {
    let server = Server::start(move |request: Request<Bytes>| {
        let encoded = encoded.clone();
        async move {
            assert_eq!(request.headers()["accept-encoding"], "gzip");
            Ok(Response::builder().header("content-encoding", "GZIP").body(Body::from(encoded)).unwrap())
        }
    })
    .await;
    let client = HttpClient::new(Options { gzip: true, ..Options::default() });
    let answer = client.send(Request::get(server.url()).body(Bytes::new()).unwrap()).await.unwrap();
    assert!(!answer.headers().contains_key("content-encoding") && !answer.headers().contains_key("content-length"));
    answer.into_body().read_all(1 << 20).await
}

#[tokio::test]
async fn decompresses_an_answer_it_asked_to_be_compressed() {
    let text: Vec<u8> = (0..50_000_u32).flat_map(|n| n.to_le_bytes()).collect();
    assert_eq!(unzipped(zip(&text)).await.unwrap(), text);
    assert_eq!(unzipped([zip(b"one,"), zip(b"two")].concat()).await.unwrap(), "one,two");
    assert_eq!(unzipped(Vec::new()).await.unwrap(), "");
}

#[tokio::test]
async fn refuses_a_compressed_answer_that_is_not_whole() {
    let whole = zip(b"some text that is compressed");
    for length in [1, 5, 12, whole.len() - 9, whole.len() - 1] {
        assert!(matches!(unzipped(whole[..length].to_vec()).await, Err(ReadError::Broken(_))), "{length}");
    }
    assert!(matches!(unzipped([whole, b"garbage".to_vec()].concat()).await, Err(ReadError::Broken(_))));
    assert!(matches!(unzipped(b"plain text".to_vec()).await, Err(ReadError::Broken(_))));
}

#[tokio::test]
async fn stops_decompressing_at_the_limit() {
    let zeros = zip(&vec![0; 64 << 20]);
    assert!(matches!(unzipped(zeros).await, Err(ReadError::TooLarge)));
}

#[tokio::test]
async fn leaves_an_encoding_the_caller_did_not_ask_the_client_for() {
    let asked = Arc::new(AtomicUsize::new(0));
    let encoded = zip(b"text");
    let server = {
        let (asked, encoded) = (asked.clone(), encoded.clone());
        Server::start(move |request: Request<Bytes>| {
            asked.fetch_add(usize::from(request.headers().contains_key("accept-encoding")), Ordering::Relaxed);
            let encoded = encoded.clone();
            async move { Ok(Response::builder().header("content-encoding", "gzip").body(Body::from(encoded)).unwrap()) }
        })
        .await
    };
    let get = || Request::get(server.url());
    let plain = HttpClient::new(Options::default());
    let zipping = HttpClient::new(Options { gzip: true, ..Options::default() });
    for (client, request) in [
        (&plain, get()),
        (&zipping, get().header("range", "bytes=0-9")),
        (&zipping, get().header("accept-encoding", "gzip")),
    ] {
        let answer = client.send(request.body(Bytes::new()).unwrap()).await.unwrap();
        assert_eq!(answer.headers()["content-encoding"], "gzip");
        assert_eq!(answer.into_body().read_all(100).await.unwrap(), encoded);
    }
    assert_eq!(asked.load(Ordering::Relaxed), 1);
    let head = zipping.send(Request::head(server.url()).body(Bytes::new()).unwrap()).await.unwrap();
    assert_eq!((head.status(), asked.load(Ordering::Relaxed)), (StatusCode::OK, 1));
}
