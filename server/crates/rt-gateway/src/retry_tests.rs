//! The retries of a gateway whose clock moves only when it waits.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use async_trait::async_trait;
use bytes::Bytes;
use ctx::{Canceled, Ctx};
use futures::stream;
use http::header::{CONTENT_TYPE, HeaderName, LOCATION, RETRY_AFTER};
use http::{Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::StreamBody;
use httpc::testing::Server;
use httpc::{Body, Client, HttpClient, ReadError};
use tokio::sync::Notify;

use crate::retry::{self, ATTEMPTS, BUDGET, MAX_WAIT, Pace, SystemPace};
use crate::{Backend, Gateway, ResponsesKeyBackend, ResponsesKeyOptions};

const NOW: i64 = 1_800_000_000_000;

const REQUEST: &str = r#"{"model":"fixture-model","input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the guide."}]}],"stream":true}"#;

const EVENTS: &str = concat!(
    "event: response.created\n",
    r#"data: {"type":"response.created","response":{"id":"resp-1"}}"#,
    "\n\nevent: response.completed\n",
    r#"data: {"type":"response.completed","response":{"id":"resp-1","status":"completed","output":[],"#,
    r#""usage":{"input_tokens":12,"output_tokens":3}}}"#,
    "\n\n",
);

/// A clock that moves only by the waits, which it keeps, without randomness.
#[derive(Default)]
struct Clock(Mutex<Vec<Duration>>);

impl Clock {
    fn waits(&self) -> Vec<Duration> {
        self.0.lock().unwrap().clone()
    }
}

#[async_trait]
impl Pace for Clock {
    fn now(&self) -> i64 {
        NOW + self.waits().iter().sum::<Duration>().as_millis() as i64
    }

    async fn wait(&self, ctx: &Ctx, duration: Duration) -> base::Result<()> {
        ctx.check()?;
        self.0.lock().unwrap().push(duration);
        Ok(())
    }

    fn jitter(&self) -> f64 {
        0.0
    }
}

/// A pace whose waits last until their context ends.
#[derive(Default)]
struct Waiting {
    began: Notify,
    ended: Mutex<Vec<base::Error>>,
}

#[async_trait]
impl Pace for Waiting {
    fn now(&self) -> i64 {
        NOW
    }

    async fn wait(&self, ctx: &Ctx, _: Duration) -> base::Result<()> {
        self.began.notify_one();
        let ended = ctx.done().await;
        self.ended.lock().unwrap().push(ended.clone());
        Err(ended)
    }

    fn jitter(&self) -> f64 {
        0.0
    }
}

type Answer = Box<dyn Fn() -> base::Result<Response<Body>> + Send + Sync>;

/// Answers each attempt with the next of its answers, and with the last one again.
struct Script {
    answers: Vec<Answer>,
    sent: Mutex<Vec<Bytes>>,
}

impl Script {
    fn new(answers: impl IntoIterator<Item = Answer>) -> Arc<Script> {
        Arc::new(Script { answers: answers.into_iter().collect(), sent: Mutex::default() })
    }

    fn sent(&self) -> Vec<Bytes> {
        self.sent.lock().unwrap().clone()
    }
}

#[async_trait]
impl Backend for Script {
    async fn probe(&self, _: &Ctx) -> base::Result<()> {
        Ok(())
    }

    async fn respond(&self, _: &Ctx, request: Bytes) -> base::Result<Response<Body>> {
        let attempt = {
            let mut sent = self.sent.lock().unwrap();
            sent.push(request);
            sent.len() - 1
        };
        self.answers[attempt.min(self.answers.len() - 1)]()
    }
}

fn answer(status: u16, kind: &str, body: impl Into<Body>) -> Response<Body> {
    Response::builder().status(status).header(CONTENT_TYPE, kind).body(body.into()).unwrap()
}

fn refused(status: u16) -> Answer {
    Box::new(move || Ok(answer(status, "application/json", r#"{"message":"provider detail"}"#)))
}

fn refused_with(status: u16, name: HeaderName, value: &str) -> Answer {
    let value = value.to_owned();
    Box::new(move || {
        let mut refusal = answer(status, "application/json", r#"{"message":"provider detail"}"#);
        refusal.headers_mut().insert(name.clone(), value.parse().unwrap());
        Ok(refusal)
    })
}

fn streamed() -> Answer {
    Box::new(|| Ok(answer(200, "text/event-stream", EVENTS)))
}

fn failed(error: impl Fn() -> base::Error + Send + Sync + 'static) -> Answer {
    Box::new(move || Err(error()))
}

fn lost() -> base::Error {
    httpc::Error::unanswered(base::err!("the connection ended")).into()
}

async fn start(backend: Arc<dyn Backend>, pace: Arc<dyn Pace>) -> Gateway {
    Gateway::start_with(&Ctx::background(), "fixture-model", backend, pace).await.unwrap()
}

/// Sends the request and answers the status and the body, as far as it arrived.
async fn send(gateway: &Gateway) -> (StatusCode, Result<Bytes, ReadError>) {
    let request = Request::post(format!("{}/responses", gateway.base_url())).body(REQUEST.into()).unwrap();
    let answer = HttpClient::new(httpc::Options::default()).send(request).await.unwrap();
    (answer.status(), answer.into_body().read_all(1 << 20).await)
}

/// What one request through a gateway with this backend is answered, its attempts and its waits. Every request is one
/// recorded call, whether its answer was complete or not.
async fn outcome(answers: impl IntoIterator<Item = Answer>) -> (StatusCode, bool, usize, Vec<Duration>) {
    let (script, clock) = (Script::new(answers), Arc::<Clock>::default());
    let gateway = start(script.clone(), clock.clone()).await;
    let (status, body) = send(&gateway).await;
    let is_streamed = body.as_ref().is_ok_and(|body| body == EVENTS);
    assert!(!body.is_ok_and(|body| String::from_utf8_lossy(&body).contains("provider detail")));
    let calls = gateway.calls();
    assert_eq!(calls.iter().map(|call| call.failed).collect::<Vec<_>>(), [!is_streamed]);
    (status, is_streamed, script.sent().len(), clock.waits())
}

#[tokio::test]
async fn a_throttled_request_is_sent_again_and_the_stream_that_follows_is_forwarded() {
    let drained = Arc::new(AtomicUsize::new(0));
    let throttled: Answer = {
        let drained = drained.clone();
        Box::new(move || {
            // Counts how often the refusal was read to its end, after which its connection is free again.
            let drained = drained.clone();
            let end = stream::poll_fn(move |_| {
                drained.fetch_add(1, Ordering::Relaxed);
                std::task::Poll::Ready(None::<Result<Frame<Bytes>, httpc::Error>>)
            });
            let body = stream::iter([Ok(Frame::data(Bytes::from("provider detail")))]);
            Ok(answer(429, "application/json", Body::new(StreamBody::new(futures::StreamExt::chain(body, end)))))
        })
    };
    let (script, clock) = (Script::new([throttled, streamed()]), Arc::<Clock>::default());
    let gateway = start(script.clone(), clock.clone()).await;
    let (status, body) = send(&gateway).await;
    assert_eq!((status, body.unwrap()), (StatusCode::OK, EVENTS.into()));
    let sent = script.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
    assert_eq!(drained.load(Ordering::Relaxed), 1);
    assert_eq!(clock.waits(), [Duration::from_millis(500)]);
    // The client made one request, so one successful call is recorded.
    let calls = gateway.calls();
    assert_eq!((calls.len(), calls[0].failed, calls[0].input_tokens), (1, false, Some(12)));
}

#[tokio::test]
async fn each_transient_refusal_and_a_lost_connection_are_tried_again() {
    let unreachable = || lost().context("the AWS credentials of the runtime");
    let first = [500, 502, 503, 504].map(refused).into_iter().chain([failed(lost), failed(unreachable)]);
    for (index, first) in first.enumerate() {
        let (status, is_streamed, attempts, _) = outcome([first, streamed()]).await;
        assert_eq!((status, is_streamed, attempts), (StatusCode::OK, true, 2), "{index}");
    }
}

#[tokio::test]
async fn waits_as_long_as_the_provider_asks_but_not_past_the_longest_wait() {
    let date =
        |seconds: i64| httpdate::fmt_http_date(UNIX_EPOCH + Duration::from_millis((NOW + seconds * 1000) as u64));
    for (asked, wait) in [
        ("7".to_owned(), 7_000),
        (" 7 ".to_owned(), 7_000),
        (date(9), 9_000),
        ("3600".to_owned(), 20_000),
        (i64::MAX.to_string(), 20_000),
        // What cannot be read, is over or is shorter than the backoff asks for nothing.
        ("99999999999999999999".to_owned(), 500),
        ("-7".to_owned(), 500),
        (i64::MIN.to_string(), 500),
        ("0".to_owned(), 500),
        ("soon".to_owned(), 500),
        (date(-9), 500),
    ] {
        let (status, _, _, waits) = outcome([refused_with(429, RETRY_AFTER, &asked), streamed()]).await;
        assert_eq!((status, waits), (StatusCode::OK, vec![Duration::from_millis(wait)]), "{asked}");
    }
}

#[tokio::test]
async fn the_client_is_refused_once_the_budget_is_spent() {
    for (first, attempts) in [
        // By attempts.
        (refused(503), ATTEMPTS as usize),
        (failed(lost), ATTEMPTS as usize),
        // By time: three waits of twenty seconds fill the minute.
        (refused_with(429, RETRY_AFTER, "3600"), 4),
    ] {
        let (status, is_streamed, sent, waits) = outcome([first]).await;
        assert_eq!((status, is_streamed, sent), (StatusCode::BAD_GATEWAY, false, attempts));
        assert!(waits.iter().all(|wait| *wait <= MAX_WAIT), "{waits:?}");
        assert!(waits.iter().sum::<Duration>() <= BUDGET, "{waits:?}");
    }
}

#[tokio::test]
async fn an_answer_that_is_no_transient_refusal_is_never_asked_for_again() {
    let broken: Answer = Box::new(|| {
        let body =
            stream::iter([Ok(Frame::data(Bytes::from(&EVENTS[..40]))), Err(httpc::Error::unanswered(lost()))]);
        Ok(answer(200, "text/event-stream", Body::new(StreamBody::new(body))))
    });
    for (case, first, status) in [
        ("a bad request", refused(400), 502),
        ("a forbidden request", refused(403), 502),
        ("a redirect", refused_with(307, LOCATION, "https://attacker.example/"), 502),
        ("a credential failure", failed(|| base::err!("the AWS credentials of the runtime")), 502),
        ("an answer of another kind", Box::new(|| Ok(answer(200, "text/html", "<html>"))) as Answer, 502),
        ("an answer of no kind", Box::new(|| Ok(Response::new(Body::from("{}")))), 502),
        ("a stream that breaks off", broken, 200),
    ] {
        let (answered, is_streamed, attempts, waits) = outcome([first, streamed()]).await;
        assert_eq!((answered.as_u16(), is_streamed, attempts), (status, false, 1), "{case}");
        assert!(waits.is_empty(), "{case}");
    }
}

#[tokio::test]
async fn stops_waiting_to_retry_when_the_client_goes_away() {
    let (script, pace) = (Script::new([refused(429), streamed()]), Arc::<Waiting>::default());
    let gateway = Arc::new(start(script.clone(), pace.clone()).await);
    let client = {
        let gateway = gateway.clone();
        tokio::spawn(async move { send(&gateway).await })
    };
    pace.began.notified().await;
    client.abort();
    assert!(client.await.unwrap_err().is_cancelled());
    // The wait ends although the gateway goes on.
    while gateway.calls().is_empty() {
        tokio::task::yield_now().await;
    }
    assert!(gateway.calls()[0].failed);
    assert!(pace.ended.lock().unwrap()[0].is(&Canceled));
    gateway.close().await;
    assert_eq!((script.sent().len(), gateway.calls().len()), (1, 1));
}

#[tokio::test]
async fn stops_waiting_to_retry_when_the_gateway_closes() {
    let (script, pace) = (Script::new([refused(503), streamed()]), Arc::<Waiting>::default());
    let gateway = start(script.clone(), pace.clone()).await;
    let close = async {
        pace.began.notified().await;
        // Closing cancels the request that waits and is done only once that one ended.
        gateway.close().await;
        assert_eq!((pace.ended.lock().unwrap().len(), gateway.calls().len()), (1, 1));
    };
    let request = Request::post(format!("{}/responses", gateway.base_url())).body(REQUEST.into()).unwrap();
    let client = HttpClient::new(httpc::Options::default());
    let (_, sent) = tokio::join!(close, client.send(request));
    assert!(sent.map_or(true, |answer| answer.status() == StatusCode::BAD_GATEWAY));
    assert_eq!(script.sent().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_wait_between_attempts_ends_with_its_context() {
    let (ctx, work) = Ctx::background().with_cancel();
    SystemPace.wait(&ctx, Duration::ZERO).await.unwrap();
    SystemPace.wait(&ctx, Duration::from_secs(3600)).await.unwrap();
    work.cancel();
    assert!(SystemPace.wait(&ctx, Duration::from_secs(3600)).await.unwrap_err().is(&Canceled));
}

#[test]
fn the_waits_grow_and_stay_within_the_longest_wait() {
    for jitter in [0.0, 1.0, SystemPace.jitter()] {
        let waits: Vec<_> = (1..=40).map(|attempt| retry::delay(attempt, Duration::ZERO, jitter)).collect();
        assert!(waits.iter().all(|wait| *wait > Duration::ZERO && *wait <= MAX_WAIT), "{waits:?}");
        assert!(waits.windows(2).all(|pair| pair[0] <= pair[1]), "{waits:?}");
    }
    let seconds =
        |jitter| [1, 2, 3, 4, 5, 6].map(|attempt| retry::delay(attempt, Duration::ZERO, jitter).as_millis());
    assert_eq!(seconds(0.0), [500, 1_000, 2_000, 4_000, 8_000, 10_000]);
    assert_eq!(seconds(1.0), [1_000, 2_000, 4_000, 8_000, 16_000, 20_000]);
}

#[tokio::test]
async fn a_key_endpoint_is_asked_again_when_it_throttles_and_its_redirect_is_not_followed() {
    let asked = Arc::<Mutex<Vec<String>>>::default();
    let arrived = asked.clone();
    let server = Server::start(move |request: Request<Bytes>| {
        let path = request.uri().path().to_owned();
        let mut arrived = arrived.lock().unwrap();
        let answered = match path.as_str() {
            "/throttled/responses" if arrived.is_empty() => refused_with(429, RETRY_AFTER, "2")(),
            "/throttled/responses" => streamed()(),
            _ => refused_with(307, LOCATION, "/elsewhere")(),
        };
        arrived.push(path);
        std::future::ready(Ok(answered.unwrap()))
    })
    .await;
    for (path, status, waits) in [("throttled", 200, vec![Duration::from_secs(2)]), ("redirected", 502, vec![])] {
        let clock = Arc::<Clock>::default();
        let backend = ResponsesKeyBackend::new(ResponsesKeyOptions {
            model: "fixture-model".into(),
            load_key: Arc::new(|| Ok("fixture-key".into())),
            endpoint: Some(format!("{}/{path}/", server.url())),
            allow_local_test_urls: true,
        });
        let gateway = start(Arc::new(backend), clock.clone()).await;
        let (answered, body) = send(&gateway).await;
        assert_eq!((answered.as_u16(), clock.waits()), (status, waits), "{path}");
        assert_eq!(body.unwrap() == EVENTS, path == "throttled");
    }
    assert_eq!(*asked.lock().unwrap(), ["/throttled/responses", "/throttled/responses", "/redirected/responses"]);
}
