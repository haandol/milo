//! A server for tests: any [`Client`], such as a closure that answers requests, behind a loopback port.

use std::sync::Arc;

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};

use crate::{Client, Error};

/// Answers over plain HTTP/1.1 until it is dropped. The requests it sees state the path and query they were sent with, not
/// a whole URL.
pub struct Server {
    url: String,
    accepting: JoinHandle<()>,
}

impl Server {
    /// Answers with what `answers` does; a request it fails is left without an answer and its connection closed.
    pub async fn start(answers: impl Client + 'static) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a loopback port");
        let url = format!("http://{}", listener.local_addr().expect("the port that was bound"));
        let answers = Arc::new(answers);
        let accepting = tokio::spawn(async move {
            // The connections end with this task.
            let mut connections = JoinSet::new();
            while let Ok((stream, _)) = listener.accept().await {
                let answers = answers.clone();
                connections.spawn(async move {
                    let service = service_fn(|request: http::Request<hyper::body::Incoming>| {
                        let answers = answers.clone();
                        async move {
                            let (head, body) = request.into_parts();
                            let body: Bytes = body.collect().await.map_err(Error::unanswered)?.to_bytes();
                            answers.send(http::Request::from_parts(head, body)).await
                        }
                    });
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;
                });
            }
        });
        Server { url, accepting }
    }

    /// `http://127.0.0.1:port`, without a path.
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}
