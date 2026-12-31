use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt, stream};
use http::{Method, Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::StreamBody;
use httpc::testing::Server;
use httpc::{Body, Client, HttpClient, Options, ReadError, target};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

fn client() -> HttpClient {
    HttpClient::new(Options::default())
}

fn get(url: &str) -> Request<Bytes> {
    Request::get(url).body(Bytes::new()).unwrap()
}

#[tokio::test]
async fn sends_a_request_and_reads_its_answer() {
    let server = Server::start(|request: Request<Bytes>| async move {
        assert_eq!((request.method(), request.uri().to_string().as_str()), (&Method::POST, "/a%2Fb?c=d"));
        assert_eq!(request.headers()["x-key"], "value");
        assert_eq!(request.headers()["user-agent"], "milo");
        assert_eq!(request.headers()["content-length"], "4");
        Ok(Response::builder()
            .status(StatusCode::CREATED)
            .header("x-answer", "1")
            .body(request.into_body().into())
            .unwrap())
    })
    .await;
    let request =
        Request::post(format!("{}/a%2Fb?c=d", server.url())).header("x-key", "value").body("text".into()).unwrap();
    let answer = client().send(request).await.unwrap();
    assert_eq!((answer.status(), &answer.headers()["x-answer"]), (StatusCode::CREATED, &"1".parse().unwrap()));
    assert_eq!(answer.into_body().read_all(4).await.unwrap(), "text");
}

#[tokio::test]
async fn reads_an_answer_with_hundreds_of_headers() {
    let server = Server::start(|_: Request<Bytes>| async {
        let answer =
            (0..500).fold(Response::builder(), |answer, at| answer.header(format!("x-{at}"), "a".repeat(100)));
        Ok(answer.body(Body::empty()).unwrap())
    })
    .await;
    let answer = client().send(get(server.url())).await.unwrap();
    assert_eq!(answer.headers().keys().filter(|name| name.as_str().starts_with("x-")).count(), 500);
}

#[tokio::test]
async fn follows_no_redirect() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = {
        let seen = seen.clone();
        Server::start(move |request: Request<Bytes>| {
            seen.lock().unwrap().push(request.uri().path().to_owned());
            async {
                Ok(Response::builder()
                    .status(StatusCode::FOUND)
                    .header("location", "/other")
                    .body(Body::empty())
                    .unwrap())
            }
        })
        .await
    };
    let answer = client().send(get(&format!("{}/first", server.url()))).await.unwrap();
    assert_eq!((answer.status(), &answer.headers()["location"]), (StatusCode::FOUND, &"/other".parse().unwrap()));
    assert_eq!(*seen.lock().unwrap(), ["/first"]);
}

#[tokio::test]
async fn hands_over_a_body_as_it_arrives() {
    let (parts, sent) = mpsc::channel::<&'static str>(1);
    let body = Mutex::new(Some(Body::new(StreamBody::new(stream::unfold(sent, |mut sent| async move {
        let part = sent.recv().await?;
        Some((Ok::<_, base::Shared>(Frame::data(Bytes::from(part))), sent))
    })))));
    let server = Server::start(move |_: Request<Bytes>| {
        let body = body.lock().unwrap().take().unwrap();
        async { Ok(Response::new(body)) }
    })
    .await;
    let mut body = client().send(get(server.url())).await.unwrap().into_body();
    parts.send("one").await.unwrap();
    assert_eq!(body.chunk().await.unwrap().unwrap(), "one");
    parts.send("two").await.unwrap();
    assert_eq!(body.chunk().await.unwrap().unwrap(), "two");
    drop(parts);
    assert!(body.chunk().await.unwrap().is_none() && body.chunk().await.unwrap().is_none());
}

#[tokio::test]
async fn says_that_a_refused_connection_sent_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    assert!(!client().send(get(&url)).await.unwrap_err().may_have_arrived());
    assert!(!client().send(get("/no-host")).await.unwrap_err().may_have_arrived());
}

/// Accepts one connection after another and does to each what `serve` does.
async fn listen<A: Future<Output = ()> + Send>(
    mut serve: impl FnMut(tokio::net::TcpStream) -> A + Send + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            serve(stream).await;
        }
    });
    url
}

#[tokio::test]
async fn says_that_a_request_without_an_answer_may_have_arrived() {
    let url = listen(|mut stream| async move {
        let _ = stream.read(&mut [0; 1024]).await;
    })
    .await;
    assert!(client().send(get(&url)).await.unwrap_err().may_have_arrived());
}

#[tokio::test]
async fn says_that_a_failed_handshake_sent_nothing() {
    let url = listen(|mut stream| async move {
        let _ = stream.read(&mut [0; 1024]).await;
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
    })
    .await;
    let error = client().send(get(&url.replace("http://", "https://"))).await.unwrap_err();
    assert!(!error.may_have_arrived());
}

#[tokio::test]
async fn sends_a_request_once_however_it_fails() {
    let (arrived, mut requests) = mpsc::unbounded_channel();
    let url = listen(move |mut stream| {
        let arrived = arrived.clone();
        async move {
            let _ = stream.read(&mut [0; 1024]).await;
            arrived.send(()).unwrap();
        }
    })
    .await;
    assert!(client().send(get(&url)).await.is_err());
    assert_eq!((requests.recv().await, requests.try_recv().is_err()), (Some(()), true));
}

#[tokio::test]
async fn reports_an_answer_whose_connection_broke() {
    let url = listen(|mut stream| async move {
        let _ = stream.read(&mut [0; 1024]).await;
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\nshort").await;
    })
    .await;
    let answer = client().send(get(&url)).await.unwrap();
    assert!(matches!(answer.into_body().read_all(100).await, Err(ReadError::Broken(_))));
}

/// How many connections `requests` requests arrive on, with `pause` between them.
async fn connections(requests: usize, pause: Duration) -> usize {
    let (peer, mut peers) = mpsc::unbounded_channel();
    let url = listen(move |mut stream| {
        peer.send(()).unwrap();
        async move {
            tokio::spawn(async move {
                while stream.read(&mut [0; 1024]).await.is_ok_and(|read| read > 0) {
                    stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await.unwrap();
                }
            });
        }
    })
    .await;
    let client = client();
    for _ in 0..requests {
        client.send(get(&url)).await.unwrap().into_body().read_all(0).await.unwrap();
        // The clock stands still only between the requests, for which the sockets need it.
        tokio::time::pause();
        tokio::time::advance(pause).await;
        tokio::time::resume();
    }
    let mut count = 0;
    while peers.try_recv().is_ok() {
        count += 1;
    }
    count
}

#[tokio::test]
async fn keeps_a_connection_for_a_few_seconds_only() {
    assert_eq!(connections(3, Duration::from_secs(1)).await, 1);
    assert_eq!(connections(3, Duration::from_secs(5)).await, 3);
}

#[test]
fn addresses_what_the_url_was_read_as() {
    let address = |text: &str| target(&uri::parse(text).unwrap()).map(|uri| uri.to_string());
    assert_eq!(
        address("https://user:pw@Host:8443/a%2Fb/../c?q=%zz#f").unwrap(),
        "https://Host:8443/a%2Fb/../c?q=%zz"
    );
    assert_eq!(address("http://[::1]:80/é").unwrap(), "http://[::1]:80/%C3%A9");
    assert_eq!(address("https://bücher.example:8443/").unwrap(), "https://xn--bcher-kva.example:8443/");
    for text in ["/a", "mailto:a@b", "https://h/?a b"] {
        assert!(!address(text).unwrap_err().may_have_arrived(), "{text}");
    }
}

#[tokio::test]
async fn takes_a_closure_for_a_client() {
    let client: Arc<dyn Client> = Arc::new(|request: Request<Bytes>| async move {
        match request.uri().path() {
            "/lost" => Err(httpc::Error::unanswered(base::err!("lost"))),
            _ => Ok(Response::new(Body::from("text"))),
        }
    });
    assert_eq!(client.send(get("https://h/")).await.unwrap().into_body().read_all(9).await.unwrap(), "text");
    assert!(client.send(get("https://h/lost")).await.unwrap_err().may_have_arrived());
    let all = stream::iter(0..3).then(|_| client.send(get("https://h/"))).collect::<Vec<_>>().await;
    assert!(all.iter().all(Result::is_ok));
}
