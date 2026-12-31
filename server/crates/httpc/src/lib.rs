//! The HTTP client every outgoing request goes through, those of the AWS SDK too.
//!
//! [`Client`] is the port the server's code holds; [`HttpClient`] is its one implementation, and in tests a closure that
//! answers requests is a client too. A client sends a request once: it follows no redirect, keeps no cookie, repeats
//! nothing that may have reached the server ([`Error::may_have_arrived`]) and has no time limit but for connecting. The
//! caller bounds a request, its answer's body included, with its `Ctx`.

mod body;
mod client;
mod connect;
mod proxies;
#[doc(hidden)]
pub mod testing;

use std::fmt;

use async_trait::async_trait;
use bytes::Bytes;
use http::{Request, Response, Uri};

pub use body::{Body, ReadError};
pub use client::{HttpClient, Options};
#[doc(hidden)]
pub use proxies::Proxies;

/// Sends requests.
#[async_trait]
pub trait Client: Send + Sync {
    /// Sends the request and answers when the head of its answer is there, whatever its status.
    async fn send(&self, request: Request<Bytes>) -> Result<Response<Body>, Error>;
}

#[async_trait]
impl<F, A> Client for F
where
    F: Fn(Request<Bytes>) -> A + Send + Sync,
    A: Future<Output = Result<Response<Body>, Error>> + Send,
{
    async fn send(&self, request: Request<Bytes>) -> Result<Response<Body>, Error> {
        self(request).await
    }
}

/// Why a request has no answer.
#[derive(Clone, Debug)]
pub struct Error {
    may_have_arrived: bool,
    cause: base::Shared,
}

impl Error {
    /// A request that was not sent: it is none, or no connection was made to send it on.
    pub fn unsent(cause: impl Into<base::Error>) -> Error {
        Error { may_have_arrived: false, cause: cause.into().into_std() }
    }

    /// A request that was sent, or partly, before the connection failed.
    pub fn unanswered(cause: impl Into<base::Error>) -> Error {
        Error { may_have_arrived: true, cause: cause.into().into_std() }
    }

    /// Whether the server can have received the request, so that what it asked for may have happened.
    pub fn may_have_arrived(&self) -> bool {
        self.may_have_arrived
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what =
            if self.may_have_arrived { "a request without an answer" } else { "a request that was not sent" };
        write!(f, "{what}: {}", self.cause)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// Where a request for `url` goes. The parts are those the caller checked: no other parser reads the URL again. The user
/// information and the fragment are left out, and a host beyond ASCII is written as the name the DNS knows.
pub fn target(url: &uri::Url) -> Result<Uri, Error> {
    let mut host = url.host().into_owned();
    if !host.is_ascii() {
        let name = idna::domain_to_ascii(&url.hostname())
            .map_err(|_| Error::unsent(base::err!("a host name the DNS cannot know")))?;
        host = match url.port() {
            "" => name,
            port => format!("{name}:{port}"),
        };
    }
    Uri::builder()
        .scheme(url.scheme())
        .authority(host)
        .path_and_query(url.request_uri())
        .build()
        .map_err(Error::unsent)
}
