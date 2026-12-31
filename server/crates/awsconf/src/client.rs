//! The server's HTTP client as the SDK calls it.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use aws_smithy_runtime_api::client::http::{
    HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpClient, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::result::ConnectorError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::body::SdkBody;
use http_body_util::BodyExt;

/// What sends the calls of the clients that are configured with it: a client without proxies, or in tests a closure that
/// answers requests.
pub fn http_client(client: impl httpc::Client + 'static) -> SharedHttpClient {
    SharedHttpClient::new(Sender { client: Arc::new(client), limit: None })
}

/// The client of the server itself, which goes through the proxies the environment names.
pub fn environment_http_client() -> SharedHttpClient {
    http_client(httpc::HttpClient::new(httpc::Options { environment_proxies: true, gzip: false }))
}

struct Sender {
    client: Arc<dyn httpc::Client>,
    /// How long the head of an answer may take.
    limit: Option<Duration>,
}

impl fmt::Debug for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sender")
    }
}

impl HttpClient for Sender {
    /// The providers of a container's and a machine's credentials give up early on a service that is not there.
    fn http_connector(&self, settings: &HttpConnectorSettings, _: &RuntimeComponents) -> SharedHttpConnector {
        let limit = settings.read_timeout().map(|read| settings.connect_timeout().unwrap_or_default() + read);
        SharedHttpConnector::new(Sender { client: self.client.clone(), limit })
    }
}

impl HttpConnector for Sender {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let client = self.client.clone();
        let limit = self.limit;
        HttpConnectorFuture::new(async move {
            let sent = send(&*client, request);
            match limit {
                Some(limit) => tokio::time::timeout(limit, sent)
                    .await
                    .map_err(|error| ConnectorError::timeout(error.into()))?,
                None => sent.await,
            }
        })
    }
}

async fn send(client: &dyn httpc::Client, request: HttpRequest) -> Result<HttpResponse, ConnectorError> {
    let request = request.try_into_http1x().map_err(|error| ConnectorError::user(error.into()))?;
    let (head, body) = request.into_parts();
    // Every body the server sends is in memory already.
    let body = body.collect().await.map_err(ConnectorError::user)?.to_bytes();
    let request = http::Request::from_parts(head, body);
    let answer = client.send(request).await.map_err(|error| ConnectorError::io(error.into()))?;
    HttpResponse::try_from(answer.map(SdkBody::from_body_1_x))
        .map_err(|error| ConnectorError::other(error.into(), None))
}
