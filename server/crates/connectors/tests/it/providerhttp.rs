use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use connectors::providerhttp::{Client, MAX_BYTES, Options, TIMEOUT};
use connectors::values::NotAbsoluteUrl;
use ctx::Ctx;
use domain::{Code, Failure, code_of};
use http::{Method, Request, Response};
use httpc::testing::Server;
use httpc::{Body, HttpClient};
use jsjson::{Value, obj};

const ORIGIN: &str = "https://api.github.com";

fn answer(status: u16, body: impl Into<Body>) -> Result<Response<Body>, httpc::Error> {
    Ok(Response::builder().status(status).body(body.into()).unwrap())
}

/// A client of one provider that answers what `answers` does.
fn client<F>(answers: F) -> Client
where
    F: Fn(Request<Bytes>) -> Result<Response<Body>, httpc::Error> + Send + Sync + 'static,
{
    let http = move |request| std::future::ready(answers(request));
    Client::new(Arc::new(http), vec![ORIGIN.into()], false)
}

fn write<'a>() -> Options<'a> {
    Options { method: Method::POST, body: Some(obj! {}.into()), ..Options::default() }
}

async fn failure(client: &Client, options: Options<'_>) -> Code {
    code_of(&client.request(&Ctx::background(), ORIGIN, "/x", &[], options).await.unwrap_err())
}

#[tokio::test]
async fn gives_no_credential_to_a_redirect() {
    let reached = Arc::new(Mutex::new(Vec::new()));
    let seen = reached.clone();
    let server = Server::start(move |request: Request<Bytes>| {
        seen.lock().unwrap().push(request.uri().path().to_owned());
        std::future::ready(Ok(Response::builder()
            .status(302)
            .header("location", "/destination")
            .body(Body::from("{}"))
            .unwrap()))
    })
    .await;
    let http = Arc::new(HttpClient::new(httpc::Options::default()));
    let client = Client::new(http, vec![server.url().into()], true);
    let headers = [("authorization", "Bearer sentinel".to_owned())];
    let ctx = Ctx::background();
    let answered = client.request(&ctx, server.url(), "/redirect", &headers, Options::default()).await;
    assert_eq!(code_of(&answered.unwrap_err()), Code::ProviderUnavailable);
    assert_eq!(*reached.lock().unwrap(), ["/redirect"]);
}

#[tokio::test]
async fn reads_a_refusal_of_the_credential_from_the_body_of_a_400() {
    let refusing = client(|_| answer(400, r#"{"errors":[{"extensions":{"type":"forbidden"}}]}"#));
    let options = |mutating, denied| Options { mutating: Some(mutating), denied, ..write() };
    let denied: Option<fn(&Value) -> bool> = Some(|body| body.member("errors").truthy());
    assert_eq!(failure(&refusing, options(true, denied)).await, Code::ProviderDenied);
    assert_eq!(failure(&refusing, options(false, denied)).await, Code::ProviderDenied);
    assert_eq!(failure(&refusing, options(true, Some(|_| false))).await, Code::OutcomeUnknown);
    assert_eq!(failure(&refusing, options(true, None)).await, Code::OutcomeUnknown);
    let unreadable = client(|_| answer(400, "not json"));
    assert_eq!(failure(&unreadable, options(false, Some(|_| true))).await, Code::ProviderUnavailable);
}

#[tokio::test]
async fn answers_a_category_for_each_status() {
    for (status, read, written) in [
        (301, Code::ProviderUnavailable, Code::OutcomeUnknown),
        (401, Code::ProviderDenied, Code::ProviderDenied),
        (403, Code::ProviderDenied, Code::ProviderDenied),
        (404, Code::ProviderUnavailable, Code::OutcomeUnknown),
        (405, Code::Conflict, Code::Conflict),
        (409, Code::Conflict, Code::Conflict),
        (412, Code::Conflict, Code::Conflict),
        (422, Code::Conflict, Code::Conflict),
        (429, Code::ProviderUnavailable, Code::OutcomeUnknown),
        (500, Code::ProviderUnavailable, Code::OutcomeUnknown),
    ] {
        let client = client(move |_| answer(status, "a provider's text"));
        assert_eq!(failure(&client, Options::default()).await, read, "{status}");
        assert_eq!(failure(&client, write()).await, written, "{status}");
    }
}

#[tokio::test]
async fn answers_null_when_there_is_nothing() {
    let value = async |status, body: &'static str, missing| {
        let client = client(move |_| answer(status, body));
        client.request(&Ctx::background(), ORIGIN, "/x", &[], Options { missing, ..Options::default() }).await
    };
    assert_eq!(value(404, "{}", true).await.unwrap(), Value::Null);
    assert_eq!(value(204, "", false).await.unwrap(), Value::Null);
    assert_eq!(value(200, "", false).await.unwrap(), Value::Null);
    assert_eq!(value(200, "null", false).await.unwrap(), Value::Null);
    assert_eq!(value(201, r#"{"id":1}"#, false).await.unwrap(), obj! { "id" => 1 }.into());
    assert_eq!(code_of(&value(200, "{", false).await.unwrap_err()), Code::ProviderUnavailable);
}

#[tokio::test]
async fn reads_an_answer_of_sixteen_mebibytes_and_no_larger_one() {
    let text = |bytes: usize| client(move |_| answer(200, format!("\"{}\"", "t".repeat(bytes - 2))));
    let answered = text(MAX_BYTES).request(&Ctx::background(), ORIGIN, "/x", &[], Options::default()).await;
    assert_eq!(answered.unwrap().as_js().unwrap().byte_len(), MAX_BYTES - 2);
    assert_eq!(failure(&text(MAX_BYTES + 1), Options::default()).await, Code::ProviderUnavailable);
}

#[tokio::test]
async fn sends_the_body_as_json_with_the_connectors_headers() {
    let client = client(|request| {
        assert_eq!((request.method(), request.uri().to_string()), (&Method::PATCH, format!("{ORIGIN}/a%2Fb?c=d")));
        assert_eq!(request.headers()["accept"], "application/vnd.github+json");
        assert_eq!(request.headers()["authorization"], "Bearer sentinel");
        assert_eq!(request.headers()["content-type"], "application/json");
        assert_eq!(request.body(), r#"{"b":1,"a":"\ud800"}"#);
        assert!(!format!("{:?}", request.headers()).contains("sentinel"));
        Ok(Response::builder().header("x-oauth-scopes", "repo").body(Body::empty()).unwrap())
    });
    let headers =
        [("accept", "application/vnd.github+json".to_owned()), ("authorization", "Bearer sentinel".to_owned())];
    let body = obj! { "b" => 1, "a" => jsjson::from_utf16(&[0xD800]) };
    let options = Options { method: Method::PATCH, body: Some(body.into()), ..Options::default() };
    let answered = client.answer(&Ctx::background(), ORIGIN, "/a%2Fb?c=d", &headers, options).await.unwrap();
    assert_eq!(answered.headers["x-oauth-scopes"], "repo");
}

#[tokio::test]
async fn sends_nothing_when_the_check_before_it_fails() {
    let sent = Arc::new(AtomicUsize::new(0));
    let counted = sent.clone();
    let client = client(move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
        answer(200, "")
    });
    let refused = |_: Ctx| async { domain::fail(Code::Forbidden) };
    assert_eq!(failure(&client, Options { authority: Some(&refused), ..write() }).await, Code::Forbidden);
    // A failure of no public category is as unclear as any other.
    let broken = |_: Ctx| async { Err(base::err!("no authority")) };
    assert_eq!(failure(&client, Options { authority: Some(&broken), ..write() }).await, Code::OutcomeUnknown);
    assert_eq!(sent.load(Ordering::Relaxed), 0);
    let granted = |_: Ctx| async { Ok(()) };
    let options = Options { authority: Some(&granted), ..write() };
    client.request(&Ctx::background(), ORIGIN, "/x", &[], options).await.unwrap();
    assert_eq!(sent.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn refuses_a_header_that_is_none_as_an_unclear_answer() {
    let client = client(|_| panic!("the request was sent"));
    let headers = [("authorization", "Bearer a\nb".to_owned())];
    let answered = client.request(&Ctx::background(), ORIGIN, "/x", &headers, Options::default()).await;
    assert_eq!(code_of(&answered.unwrap_err()), Code::ProviderUnavailable);
}

#[tokio::test]
async fn sends_a_credential_beyond_ascii_for_the_provider_to_refuse() {
    let client = client(|request| {
        assert_eq!(request.headers()["authorization"].as_bytes(), "Bearer é".as_bytes());
        assert!(request.headers()["authorization"].is_sensitive());
        answer(401, "")
    });
    let headers = [("authorization", "Bearer é".to_owned())];
    let answered = client.request(&Ctx::background(), ORIGIN, "/x", &headers, Options::default()).await;
    assert_eq!(code_of(&answered.unwrap_err()), Code::ProviderDenied);
}

#[tokio::test(start_paused = true)]
async fn ends_a_request_after_fifteen_seconds_or_with_its_context() {
    let silent = |_: Request<Bytes>| std::future::pending();
    let client = Client::new(Arc::new(silent), vec![ORIGIN.into()], false);
    let start = tokio::time::Instant::now();
    assert_eq!(failure(&client, Options::default()).await, Code::ProviderUnavailable);
    assert_eq!(start.elapsed(), TIMEOUT);

    let (ctx, cancel) = Ctx::background().with_cancel();
    let ending = async {
        tokio::task::yield_now().await;
        cancel.cancel();
    };
    let (answered, ()) = tokio::join!(client.request(&ctx, ORIGIN, "/x", &[], write()), ending);
    assert_eq!(code_of(&answered.unwrap_err()), Code::OutcomeUnknown);
    assert_eq!(start.elapsed(), TIMEOUT);
}

#[tokio::test]
async fn reaches_only_allowed_origins() {
    let http: Arc<dyn httpc::Client> =
        Arc::new(|_: Request<Bytes>| async { panic!("a request to an origin that is not allowed") });
    let allowed = ["https://api.github.com", "http://127.0.0.1:4000", "http://[::1]:4000", "http://github.example"];
    let allowed = allowed.map(String::from).to_vec();
    let client = Client::new(http.clone(), allowed.clone(), true);
    assert_eq!(client.validate_origin("HTTPS://api.GitHub.com:443/a").unwrap(), "https://api.github.com");
    for loopback in ["http://127.0.0.1:4000", "http://[::1]:4000"] {
        assert_eq!(client.validate_origin(loopback).unwrap(), loopback);
        let public = Client::new(http.clone(), allowed.clone(), false);
        assert_eq!(code_of(&public.validate_origin(loopback).unwrap_err()), Code::InvalidInput);
    }
    for refused in
        ["https://github.com", "https://token@api.github.com", "http://api.github.com", "http://github.example"]
    {
        assert_eq!(code_of(&client.validate_origin(refused).unwrap_err()), Code::InvalidInput, "{refused}");
    }
    let error = client.validate_origin("api.github.com").unwrap_err();
    assert!(error.is(&NotAbsoluteUrl) && !error.has::<Failure>());

    // The path is the provider's or the connection's, so it may lead elsewhere.
    for path in ["//github.com/x", "https://github.com/x", "http://api.github.com/x"] {
        let answered = client.request(&Ctx::background(), ORIGIN, path, &[], Options::default()).await;
        assert_eq!(code_of(&answered.unwrap_err()), Code::InvalidInput, "{path}");
    }
}

#[tokio::test]
async fn reads_pages_up_to_the_first_short_one() {
    let client = client(|request| {
        let items = match request.uri().query().unwrap() {
            "state=all&per_page=100&page=1" | "per_page=100&page=1" => 100,
            "state=all&per_page=100&page=2" => 3,
            other => panic!("asked for {other}"),
        };
        answer(200, Value::from(vec![1; items]).to_json())
    });
    let ctx = Ctx::background();
    assert_eq!(client.pages(&ctx, ORIGIN, "/issues?state=all", &[]).await.unwrap().len(), 103);
    assert_eq!(client.first_page(&ctx, ORIGIN, "/issues", &[]).await.unwrap().len(), 100);
}

#[tokio::test]
async fn refuses_pages_that_are_no_list_and_those_without_an_end() {
    let object = client(|_| answer(200, "{}"));
    let error = object.pages(&Ctx::background(), ORIGIN, "/issues", &[]).await.unwrap_err();
    assert_eq!(code_of(&error), Code::ProviderUnavailable);

    let asked = Arc::new(AtomicUsize::new(0));
    let counted = asked.clone();
    let endless = client(move |_| {
        counted.fetch_add(1, Ordering::Relaxed);
        answer(200, Value::from(vec![1; 100]).to_json())
    });
    let error = endless.pages(&Ctx::background(), ORIGIN, "/issues", &[]).await.unwrap_err();
    assert_eq!((code_of(&error), asked.load(Ordering::Relaxed)), (Code::ProviderUnavailable, 1000));
}
