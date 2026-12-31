use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base::{Error, Result, err};
use ctx::Ctx;
use domain::Code;
use futures::FutureExt;
use httpapp::{
    Answer, App, BODY_LIMIT, CONTENT_SECURITY_POLICY, Check, CookieOptions, Headers, Method, Options, Reply,
    Request, Response, Wake, handler,
};
use jsjson::{Value, obj};

use crate::{answering, app_of, headers, request};

async fn serve(app: &App, request: Request) -> Answer {
    app.serve(&Ctx::background(), request).await
}

fn failure(code: Code, message: &str) -> String {
    obj! { "error" => obj! { "code" => code.as_str(), "message" => message } }.to_json()
}

/// A check that fails with one category, counting how often it ran.
struct Refusing {
    code: Code,
    runs: AtomicUsize,
}

impl Refusing {
    fn with(code: Code) -> Arc<Refusing> {
        Arc::new(Refusing { code, runs: AtomicUsize::new(0) })
    }
}

#[async_trait]
impl Check for Refusing {
    async fn check(&self, _: &Ctx, _: &Request) -> Result<()> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        domain::fail(self.code)
    }
}

/// An announcer that counts its calls.
fn counted(calls: &Arc<AtomicUsize>) -> Wake {
    let calls = calls.clone();
    Arc::new(move |_| {
        calls.fetch_add(1, Ordering::Relaxed);
        async { Ok(()) }.boxed()
    })
}

fn ok(_: &Request, _: &mut Response) -> Result<Reply> {
    Ok(obj! { "ok" => true }.into())
}

#[tokio::test]
async fn every_answer_carries_the_guards_in_their_order() {
    let mut app = App::new(Options { now: Arc::new(|| 1_798_542_000_123), ..Options::default() });
    app.handle(
        Method::GET,
        "/",
        answering(|_, response| {
            response.set_header("cache-control", "max-age=1");
            ok(&request(Method::GET, "/"), response)
        }),
    );
    let answer = serve(&app, request(Method::GET, "/?x")).await;
    assert_eq!((answer.status, answer.body.as_ref()), (200, br#"{"ok":true}"#.as_slice()));
    let sent: Vec<_> = answer.headers.iter().map(|header| (header.name, header.value.as_str())).collect();
    assert_eq!(
        sent,
        [
            ("cache-control", "no-store"),
            ("content-type", "application/json; charset=utf-8"),
            ("x-content-type-options", "nosniff"),
            ("referrer-policy", "no-referrer"),
            ("content-security-policy", CONTENT_SECURITY_POLICY),
            ("date", "Tue, 29 Dec 2026 11:00:00 GMT"),
        ]
    );
}

#[tokio::test]
async fn a_head_request_is_answered_as_its_get_without_the_body() {
    let app = app_of(Method::GET, "/a", answering(ok));
    let (get, head) =
        (serve(&app, request(Method::GET, "/a")).await, serve(&app, request(Method::HEAD, "/a")).await);
    assert_eq!((head.status, head.body.len()), (200, 0));
    assert_eq!(head.headers.len(), get.headers.len());
    assert_eq!(head.header("content-type"), get.header("content-type"));
}

#[tokio::test]
async fn an_unknown_path_is_answered_with_its_route_or_as_the_public_failure() {
    let served = App::new(Options::default());
    let named =
        obj! { "message" => "Route POST:/api/x?y=1 not found", "error" => "Not Found", "statusCode" => 404 };
    let answer = serve(&served, request(Method::POST, "/api/x?y=1")).await;
    assert_eq!((answer.status, answer.body), (404, named.to_json().into()));

    let public = App::new(Options { api_not_found: true, ..Options::default() });
    let answer = serve(&public, request(Method::GET, "/api/x")).await;
    assert_eq!((answer.status, answer.body), (404, failure(Code::NotFound, Code::NotFound.message()).into()));
    let answer = serve(&public, request(Method::GET, "/apis")).await;
    assert_eq!(answer.status, 404);
    assert!(answer.body.starts_with(br#"{"message":"Route GET:/apis not found""#));
}

/// The route with the most literal segments serves the path, whichever was registered first; among equals the first.
#[tokio::test]
async fn the_most_literal_route_serves_the_path() {
    let mut app = App::new(Options::default());
    for pattern in ["/:a/:b", "/x/:b", "/:a/y", "/x/y", "/:other/:pair"] {
        app.handle(Method::GET, pattern, answering(move |request, _| Ok(Value::or_null(request.route()).into())));
    }
    app.handle(Method::POST, "/x/y", answering(ok));
    for (path, pattern) in [("/x/y", "/x/y"), ("/x/z", "/x/:b"), ("/z/y", "/:a/y"), ("/z/z", "/:a/:b")] {
        assert_eq!(serve(&app, request(Method::GET, path)).await.body, format!("{pattern:?}"), "{path}");
    }
    for path in ["/x/", "/x", "/x/y/", "//y"] {
        assert_eq!(serve(&app, request(Method::GET, path)).await.status, 404, "{path}");
    }
    assert_eq!(app.routes()[4..], ["GET /:other/:pair", "POST /x/y"]);
}

#[tokio::test]
async fn an_unsafe_request_of_another_origin_is_refused() {
    let mut app = App::new(Options { web_origins: vec!["https://web".to_owned()], ..Options::default() });
    app.handle(Method::POST, "/", answering(ok));
    app.handle(Method::GET, "/", answering(ok));
    let from = |method, origin| Request::new(method, "/", headers([("origin", origin)]), "");
    assert_eq!(serve(&app, from(Method::POST, "https://web")).await.status, 200);
    assert_eq!(serve(&app, from(Method::GET, "https://evil")).await.status, 200);
    assert_eq!(serve(&app, request(Method::POST, "/")).await.status, 200);
    for origin in ["https://evil", "https://web.evil", "null", "HTTPS://WEB"] {
        let answer = serve(&app, from(Method::POST, origin)).await;
        assert_eq!((answer.status, answer.body), (403, failure(Code::Forbidden, Code::Forbidden.message()).into()));
    }
}

/// The body is read before the check that authenticates, and parsed only by the route after it.
#[tokio::test]
async fn a_body_past_the_limit_is_refused_and_an_unreadable_one_only_by_its_route() {
    let mut app = app_of(Method::POST, "/", answering(|request, _| Ok(request.json_body()?.into())));
    let sent =
        |body: String| Request::new(Method::POST, "/", headers([("content-type", "application/json")]), body);
    let exact = format!("\"{}\"", "a".repeat(BODY_LIMIT - 2));
    assert_eq!(serve(&app, sent(exact.clone())).await.status, 200);
    assert_eq!(serve(&app, sent(format!("{exact} "))).await.status, 400);
    assert_eq!(serve(&app, sent("{".to_owned())).await.status, 400);
    assert_eq!(
        serve(&app, request(Method::POST, "/")).await.status,
        500,
        "a handler that answers undefined has no JSON"
    );

    let mut stated = sent("{}".to_owned());
    stated.headers.insert("content-length".to_owned(), (BODY_LIMIT + 1).to_string());
    assert_eq!(serve(&app, stated).await.status, 400);
    let elsewhere =
        Request::new(Method::POST, "/x", headers([("content-type", "text/plain")]), "a".repeat(BODY_LIMIT + 1));
    assert_eq!(serve(&app, elsewhere).await.status, 400);

    app.set_pre_handler(Refusing::with(Code::Unauthenticated));
    assert_eq!(serve(&app, sent("{".to_owned())).await.status, 401);
    assert_eq!(serve(&app, sent(format!("{exact} "))).await.status, 400);
}

#[tokio::test]
async fn the_check_before_a_handler_sees_a_request_no_route_matches() {
    let check = Refusing::with(Code::Unauthenticated);
    let mut app = App::new(Options::default());
    app.set_pre_handler(check.clone());
    app.handle(Method::GET, "/a", answering(|_, _| panic!("the check refused the request")));
    for path in ["/a", "/unknown"] {
        assert_eq!(serve(&app, request(Method::GET, path)).await.status, 401, "{path}");
    }
    assert_eq!(serve(&app, request(Method::GET, "/%")).await.status, 400);
    assert_eq!(check.runs.load(Ordering::Relaxed), 2, "a path that does not decode is answered before every check");
}

struct Tracked(Arc<AtomicBool>);

/// With tracked changes a successful unsafe request is announced only when its handler changed what they name, the
/// handler working under the context they made; a read never asks.
#[tokio::test]
async fn only_a_request_that_changed_what_the_loop_reads_is_announced() {
    let (wakes, tracked) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let tracking = tracked.clone();
    let mut app = App::new(Options {
        wake: Some(counted(&wakes)),
        changes: Some(Arc::new(move |ctx| {
            tracking.fetch_add(1, Ordering::Relaxed);
            let changed = Arc::new(AtomicBool::new(false));
            (ctx.with_value(Tracked(changed.clone())), Box::new(move || changed.load(Ordering::Relaxed)))
        })),
        ..Options::default()
    });
    let change: fn(&Ctx) =
        |ctx| ctx.value::<Tracked>().expect("the tracked context").0.store(true, Ordering::Relaxed);
    app.handle(
        Method::POST,
        "/change",
        handler(change, async |change: &fn(&Ctx), ctx: &Ctx, _: &Request, _: &mut Response| {
            change(ctx);
            Ok(obj! { "ok" => true })
        }),
    );
    app.handle(
        Method::POST,
        "/refused",
        handler(change, async |change: &fn(&Ctx), ctx: &Ctx, _: &Request, _: &mut Response| {
            change(ctx);
            domain::fail::<Value>(Code::Conflict)
        }),
    );
    app.handle(Method::POST, "/quiet", answering(ok));
    app.handle(Method::GET, "/read", answering(ok));
    for (method, path, status, announced) in [
        (Method::POST, "/quiet", 200, 0),
        (Method::POST, "/refused", 409, 0),
        (Method::POST, "/change", 200, 1),
        (Method::GET, "/read", 200, 1),
    ] {
        assert_eq!(serve(&app, request(method, path)).await.status, status, "{path}");
        assert_eq!(wakes.load(Ordering::Relaxed), announced, "{path}");
    }
    assert_eq!(tracked.load(Ordering::Relaxed), 3);
}

/// An announcement gets half a second. One that takes longer or fails changes nothing of the answer, and it is told
/// that its time is over instead of being dropped.
#[tokio::test(start_paused = true)]
async fn an_answer_waits_half_a_second_for_its_announcement() {
    let ended = Arc::new(tokio::sync::Notify::new());
    let ending = ended.clone();
    let slow: Wake = Arc::new(move |ctx| {
        let ending = ending.clone();
        async move {
            let error = ctx.done().await;
            ending.notify_one();
            Err(error)
        }
        .boxed()
    });
    let failing: Wake = Arc::new(|_| async { Err(err!("a provider's text")) }.boxed());
    let panicking: Wake = Arc::new(|_| async { panic!("private") }.boxed());
    for (wake, waited) in [(slow, 500), (failing, 0), (panicking, 0)] {
        let mut app = App::new(Options { wake: Some(wake), ..Options::default() });
        app.handle(Method::POST, "/", answering(ok));
        let started = tokio::time::Instant::now();
        assert_eq!(serve(&app, request(Method::POST, "/")).await.status, 200);
        assert_eq!(started.elapsed(), Duration::from_millis(waited));
    }
    ended.notified().await;
}

/// The response check runs after the announcement, on an answer below 400 only. Its failure replaces the status and the
/// body under the content type application/json; the other headers stay.
#[tokio::test]
async fn the_response_check_replaces_an_answer_below_400() {
    struct Ordered(Arc<Mutex<Vec<&'static str>>>);
    #[async_trait]
    impl Check for Ordered {
        async fn check(&self, _: &Ctx, request: &Request) -> Result<()> {
            assert_eq!(request.param("projectId"), Some("p"), "the check reads the route's parameters");
            self.0.lock().unwrap().push("check");
            domain::fail(Code::Forbidden)
        }
    }
    let order = Arc::new(Mutex::new(Vec::new()));
    let announced = order.clone();
    let mut app = App::new(Options {
        wake: Some(Arc::new(move |_| {
            announced.lock().unwrap().push("wake");
            async { Ok(()) }.boxed()
        })),
        ..Options::default()
    });
    app.set_response_check(Arc::new(Ordered(order.clone())));
    app.handle(
        Method::POST,
        "/api/projects/:projectId/x",
        answering(|request, response| {
            response.set_header("x-kept", "1");
            ok(request, response)
        }),
    );
    app.handle(Method::POST, "/api/projects/:projectId/fail", answering(|_, _| domain::fail(Code::Conflict)));

    let answer = serve(&app, request(Method::POST, "/api/projects/p/x")).await;
    assert_eq!(
        (answer.status, &answer.body[..]),
        (403, failure(Code::Forbidden, Code::Forbidden.message()).as_bytes())
    );
    assert_eq!(answer.header("content-type"), Some("application/json"));
    assert_eq!(answer.header("x-kept"), Some("1"));
    assert_eq!(*order.lock().unwrap(), ["wake", "check"]);

    assert_eq!(serve(&app, request(Method::POST, "/api/projects/p/fail")).await.status, 409);
    assert_eq!(order.lock().unwrap().len(), 2, "a failed answer is neither announced nor checked");
}

/// A failure that has a text of its own answers it. A failure that is no public one never shows any text but the
/// internal error's.
#[tokio::test]
async fn a_failure_answers_its_own_public_text() {
    #[derive(Debug)]
    struct OwnText;
    impl std::fmt::Display for OwnText {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("the refusal and its reasons")
        }
    }
    impl std::error::Error for OwnText {}
    let own = |code: Code| Error::because("internal detail", [OwnText.into(), code.error()]);

    let message = |error: &Error| error.find::<OwnText>().map(ToString::to_string);
    let mut app = App::new(Options { message, ..Options::default() });
    let internal = Code::InternalError.message();
    let cases = [
        ("/own", own(Code::InvalidInput), 400, failure(Code::InvalidInput, "the refusal and its reasons")),
        ("/internal", own(Code::InternalError), 500, failure(Code::InternalError, internal)),
        ("/category", Code::NotReady.error(), 409, failure(Code::NotReady, Code::NotReady.message())),
        ("/hidden", err!("a provider's text"), 500, failure(Code::InternalError, internal)),
    ];
    for (path, error, ..) in &cases {
        let error = error.clone();
        app.handle(Method::GET, path, answering(move |_, _| Err(error.clone())));
    }
    for (path, _, status, body) in &cases {
        let answer = serve(&app, request(Method::GET, path)).await;
        assert_eq!((answer.status, &answer.body[..]), (*status, body.as_bytes()), "{path}");
        assert_eq!(answer.header("content-type"), Some("application/json; charset=utf-8"));
    }
}

#[tokio::test]
async fn a_panic_is_an_internal_error_that_keeps_the_headers_and_cookies() {
    let app = app_of(
        Method::GET,
        "/",
        answering(|_, response| {
            response.set_header("x-kept", "1");
            response.clear_cookie("state", CookieOptions::default());
            panic!("private")
        }),
    );
    let answer = serve(&app, request(Method::GET, "/")).await;
    assert_eq!(
        (answer.status, &answer.body[..]),
        (500, failure(Code::InternalError, Code::InternalError.message()).as_bytes())
    );
    assert_eq!((answer.header("x-kept"), answer.cookies.len()), (Some("1"), 1));
}

#[tokio::test]
async fn a_redirect_has_no_body_and_the_status_the_handler_set() {
    let redirecting = |status: Option<u16>| {
        app_of(
            Method::GET,
            "/",
            answering(move |_, response| {
                status.into_iter().for_each(|status| response.set_status(status));
                Ok(Reply::Redirect("https://login/?a=b".to_owned()))
            }),
        )
    };
    for (set, status) in [(None, 302), (Some(303), 303)] {
        let answer = serve(&redirecting(set), request(Method::GET, "/")).await;
        assert_eq!((answer.status, answer.body.len()), (status, 0));
        assert_eq!((answer.header("location"), answer.header("content-type")), (Some("https://login/?a=b"), None));
    }
}

/// A stored record is answered as `JSON.stringify` writes it again.
#[tokio::test]
async fn a_stored_record_is_an_answer() {
    let stored = jsjson::Raw::from("{ \"b\": 1.0, \"a\": \"\\u003c\" }");
    let app = app_of(
        Method::POST,
        "/",
        answering(move |_, response| {
            response.set_status(201);
            Ok(stored.clone().into())
        }),
    );
    let answer = serve(&app, request(Method::POST, "/")).await;
    assert_eq!((answer.status, &answer.body[..]), (201, br#"{"b":1,"a":"<"}"#.as_slice()));
}

/// Two callers that ask at once share one making of the value.
#[tokio::test]
async fn a_value_is_made_once_for_a_request() {
    #[derive(Clone)]
    struct Kept(usize);
    let made = AtomicUsize::new(0);
    let request = Request::new(Method::GET, "/", Headers::new(), "");
    let kept = || {
        request.memo(async {
            tokio::task::yield_now().await;
            Kept(made.fetch_add(1, Ordering::Relaxed) + 1)
        })
    };
    let (first, second) = tokio::join!(kept(), kept());
    assert_eq!((first.0, second.0, kept().await.0), (1, 1, 1));
}
