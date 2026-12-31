//! The transport to a Code Runtime on AgentCore.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use cruntime::{Nullable, RuntimeControl, RuntimeControlOperation as Operation};
use domain::Code;
use futures::StreamExt;
use http::{Request, Response};
use http_body_util::StreamBody;
use httpc::Body;
use runtime_client::{
    AwsTransport, CONTROL_MAX_BYTES, POLL_TIMEOUT_MS, PROBE_TIMEOUT_MS, Reply, SESSION_HEADER, TERMINATION_MS,
    Target, Transport, TransportFailure, change_session, stop_token,
};

use crate::controls::{answer, assert_failure, assert_unusable, control, exact, observed, probe, probed, start};
use crate::fixture::{IMAGE_REVISION, assert_code, background, locked, recorded, step};
use crate::services::{Requests, header, refusal, service, silent};

pub fn target() -> Target {
    Target {
        arn: "arn:aws:bedrock-agentcore:us-east-1:123456789012:runtime/milo_fixture".to_owned(),
        qualifier: "live".to_owned(),
        revision: IMAGE_REVISION.to_owned(),
    }
}

/// The transport of an AgentCore that answers so, and what it was asked.
fn agentcore(
    answers: impl Fn(&Request<Bytes>) -> Result<Response<Body>, httpc::Error> + Send + Sync + 'static,
) -> (AwsTransport, Requests) {
    let (config, requests) = service(answers);
    (AwsTransport::new(target(), &config).unwrap(), requests)
}

fn in_session(session: &str, body: String) -> Response<Body> {
    answer(200, &[("content-type", "application/json"), (SESSION_HEADER, session)], body)
}

#[tokio::test]
async fn a_control_is_one_signed_call_of_the_fixed_target() {
    let (transport, requests) = agentcore(|request| {
        let is_stop = request.uri().path().ends_with("/stopruntimesession");
        Ok(in_session("session", if is_stop { "{}".to_owned() } else { probed().to_json() }))
    });
    let reply = transport.invoke(&background(), "session", &probe()).await.unwrap();
    assert_eq!(reply, Reply::Probe(crate::fixture::ready_probe()));
    transport.stop(&background(), "session", None).await.unwrap();
    assert_eq!(transport.target(), &target());
    let requests = locked(&requests);
    let [invoke, stop] = &requests[..] else { panic!("{requests:?}") };
    let runtime = "/runtimes/arn%3Aaws%3Abedrock-agentcore%3Aus-east-1%3A123456789012%3Aruntime%2Fmilo_fixture";
    assert_eq!(invoke.uri().path(), format!("{runtime}/invocations"));
    assert_eq!((invoke.method().as_str(), invoke.uri().query()), ("POST", Some("qualifier=live")));
    let stated = [SESSION_HEADER, "content-type", "accept"].map(|name| header(invoke, name));
    assert_eq!(stated, ["session", "application/json", "application/json"]);
    let authorization = header(invoke, "authorization");
    assert!(authorization.starts_with("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/"), "{authorization}");
    assert!(authorization.contains("/us-east-1/bedrock-agentcore/aws4_request"), "{authorization}");
    let body = format!(r#"{{"version":1,"operation":"probe","expectedRevision":"{IMAGE_REVISION}"}}"#);
    assert_eq!(&invoke.body()[..], body.as_bytes());

    assert_eq!(stop.uri().path(), format!("{runtime}/stopruntimesession"));
    assert_eq!((stop.uri().query(), header(stop, SESSION_HEADER)), (Some("qualifier=live"), "session"));
    let token = jsjson::parse_bytes(stop.body()).unwrap();
    assert_eq!(*token.member("clientToken"), stop_token(&target(), "session", None).into());
}

/// The recorded controls are sent as the same bytes, or refused before anything is sent: the keys in the contract's order
/// whatever order a control lists them in, records in their own, and line separators unescaped, so a control near the
/// 64 KiB limit is judged by the same text.
#[tokio::test]
async fn controls_are_sent_as_the_recorded_bytes() {
    let (transport, requests) = agentcore(|_| Ok(answer(500, &[("content-type", "application/json")], "{}")));
    let recorded = recorded("typescript-runtime.json");
    let cases = recorded.array("controlRequests").unwrap();
    let mut at_limit = 0;
    assert!(!cases.is_empty());
    for case in cases {
        let control: RuntimeControl = jsjson::decode(case.member("control").to_json().as_bytes()).unwrap();
        let answer = transport.invoke(&background(), "session", &control).await;
        let sent: Vec<Bytes> = locked(&requests).drain(..).map(Request::into_body).collect();
        match case.member("payload").as_js() {
            Some(payload) => {
                assert_eq!(sent, [Bytes::from(payload.lossy().into_owned())]);
                at_limit += usize::from(sent[0].len() == CONTROL_MAX_BYTES);
            }
            None => {
                assert_eq!(case.member("error").as_js().unwrap(), "invalid_input");
                assert_failure(&answer, TransportFailure::rejected(Code::InvalidInput));
                assert_eq!(sent, Vec::<Bytes>::new());
            }
        }
    }
    assert!(at_limit > 0, "no recorded control at the limit");
}

/// Only what the provider states before it runs anything is a refusal: a start it answers otherwise may be running, and
/// would do its paid work twice if it were taken for refused.
#[tokio::test]
async fn only_an_explicit_refusal_of_the_provider_confirms_that_nothing_ran() {
    let refusals = [
        ("AccessDeniedException", 403, TransportFailure::rejected(Code::ProviderDenied)),
        ("ValidationException", 400, TransportFailure::rejected(Code::InvalidInput)),
        ("ResourceNotFoundException", 404, TransportFailure::rejected(Code::NotFound)),
        ("ThrottlingException", 429, TransportFailure::rejected(Code::ProviderUnavailable)),
        ("ServiceQuotaExceededException", 402, TransportFailure::rejected(Code::ProviderUnavailable)),
        // The runtime was reached, or may have been.
        ("RuntimeClientError", 424, TransportFailure::uncertain(Code::ProviderUnavailable)),
        ("InternalServerException", 500, TransportFailure::uncertain(Code::ProviderUnavailable)),
        ("RetryableConflictException", 409, TransportFailure::uncertain(Code::ProviderUnavailable)),
        ("AnExceptionOfALaterRelease", 400, TransportFailure::uncertain(Code::ProviderUnavailable)),
        ("ExpiredTokenException", 403, TransportFailure::uncertain(Code::ProviderUnavailable)),
        ("", 503, TransportFailure::uncertain(Code::ProviderUnavailable)),
    ];
    for (kind, status, failure) in refusals {
        let (transport, requests) = agentcore(move |_| Ok(refusal(status, kind)));
        let answer = transport.invoke(&background(), "session", &start("p".to_owned())).await;
        assert_failure(&answer, failure);
        assert!(!format!("{:?}", answer.unwrap_err()).contains("secret provider detail"));
        // A start is never sent again, whatever the failure would allow.
        assert_eq!(locked(&requests).len(), 1, "{kind}");
    }
}

/// Nothing answered: neither a connection that failed nor an answer that broke off tells that the control did not arrive.
#[tokio::test]
async fn a_call_without_an_answer_confirms_nothing() {
    let failures: [fn() -> Result<Response<Body>, httpc::Error>; 3] = [
        || Err(httpc::Error::unsent(base::err!("connection refused"))),
        || Err(httpc::Error::unanswered(base::err!("connection reset"))),
        || {
            let part = Ok(http_body::Frame::data(Bytes::from_static(br#"{"version":"#)));
            let broken = futures::stream::iter([part, Err(base::err!("connection reset"))]);
            Ok(in_session("session", String::new()).map(|_| Body::new(StreamBody::new(broken))))
        },
    ];
    for fail in failures {
        let (transport, requests) = agentcore(move |_| fail());
        let answer = transport.invoke(&background(), "session", &start("p".to_owned())).await;
        assert_eq!(domain::code_of(answer.as_ref().unwrap_err()), Code::ProviderUnavailable);
        let failure = answer.as_ref().unwrap_err().find::<TransportFailure>();
        assert!(failure.is_none_or(|failure| !failure.is_rejection_confirmed()), "{answer:?}");
        assert_eq!(locked(&requests).len(), 1);
    }
}

/// Sets the flag once it is dropped.
struct Closed(Arc<AtomicBool>);

impl Drop for Closed {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The answer begins and never ends.
#[tokio::test]
async fn an_answer_that_stalls_is_abandoned_and_closed_once_the_caller_stops() {
    let (ctx, end) = step();
    let (end, is_closed) = (Arc::new(Mutex::new(Some(end))), Arc::<AtomicBool>::default());
    let closed = is_closed.clone();
    let (transport, _) = agentcore(move |_| {
        let (end, closed) = (end.clone(), Closed(closed.clone()));
        let part = Ok::<_, base::Error>(http_body::Frame::data(Bytes::from_static(br#"{"version":"#)));
        // The caller stops once the rest of the answer is waited for.
        let stalled = futures::stream::once(async move {
            drop(locked(&end).take());
            let _open = closed;
            std::future::pending().await
        });
        let body = StreamBody::new(futures::stream::once(std::future::ready(part)).chain(stalled));
        Ok(in_session("session", String::new()).map(|_| Body::new(body)))
    });
    let answer = transport.invoke(&ctx, "session", &probe()).await;
    assert_failure(&answer, TransportFailure::uncertain(Code::Cancelled));
    assert!(is_closed.load(Ordering::SeqCst));
}

/// A body that the caller's end cut short is not read as the provider's malformed answer.
#[tokio::test]
async fn a_cancellation_during_the_call_wins_over_what_it_answered() {
    let (ctx, end) = step();
    let end = Mutex::new(Some(end));
    let (transport, _) = agentcore(move |_| {
        drop(locked(&end).take());
        Ok(in_session("session", r#"{"version":"#.to_owned()))
    });
    let answer = transport.invoke(&ctx, "session", &probe()).await;
    assert_failure(&answer, TransportFailure::uncertain(Code::Cancelled));
}

/// Without an answer each control ends by its own bound: a probe may wait for a new compute, and a cancel or a stop for
/// the runtime's termination grace.
#[tokio::test(start_paused = true)]
async fn every_control_is_bounded_in_time() {
    let transport = AwsTransport::new(target(), &silent()).unwrap();
    let discard = RuntimeControl { hook: Nullable::Null, ..control(Operation::Discard) };
    let stall = RuntimeControl { quiet_ms: Some(120_000), ..exact(Operation::Stall) };
    let controls = [
        (probe(), PROBE_TIMEOUT_MS),
        (exact(Operation::Cancel), TERMINATION_MS),
        (exact(Operation::Status), POLL_TIMEOUT_MS),
        (start("p".to_owned()), POLL_TIMEOUT_MS),
        (stall, POLL_TIMEOUT_MS),
        // The first control of a session that was stopped waits for its new compute as a probe does.
        (discard, PROBE_TIMEOUT_MS),
    ];
    let unanswered = TransportFailure::uncertain(Code::ProviderUnavailable);
    for (control, bound) in controls {
        let started = tokio::time::Instant::now();
        assert_failure(&transport.invoke(&background(), "session", &control).await, unanswered);
        assert_eq!(started.elapsed(), Duration::from_millis(bound), "{}", control.operation.as_str());
    }
    let started = tokio::time::Instant::now();
    assert_failure(&transport.stop(&background(), "session", None).await, unanswered);
    assert_eq!(started.elapsed(), Duration::from_millis(TERMINATION_MS));
}

#[tokio::test]
async fn an_answer_for_another_session_or_without_json_is_refused() {
    let cases = [
        ("other-session", "application/json", Some(Code::Conflict)),
        ("session", "text/plain", Some(Code::ProviderUnavailable)),
        ("session", " Application/JSON ; charset=utf-8", None),
    ];
    for (session, media, code) in cases {
        let (transport, _) = agentcore(move |_| {
            Ok(answer(200, &[("content-type", media), (SESSION_HEADER, session)], probed().to_json()))
        });
        let answer = transport.invoke(&background(), "session", &probe()).await;
        match code {
            Some(code) => assert_unusable(&answer, code),
            None => assert!(matches!(answer, Ok(Reply::Probe(_))), "{answer:?}"),
        }
    }
}

#[tokio::test]
async fn an_observation_answers_the_control_about_its_execution() {
    let (transport, _) =
        agentcore(|_| Ok(in_session("session", observed("session", "work-1", crate::controls::DIGEST).to_json())));
    for control in [exact(Operation::Status), exact(Operation::Cancel), start("p".to_owned())] {
        let reply = transport.invoke(&background(), "session", &control).await.unwrap();
        assert!(matches!(reply, Reply::Observation(observed) if observed.work_id == "work-1"));
    }
}

#[tokio::test]
async fn a_stop_must_be_accepted_for_the_same_session() {
    let (transport, _) = agentcore(|_| Ok(in_session("another", "{}".to_owned())));
    assert_code(&transport.stop(&background(), "session", None).await, Code::Conflict);
    let (transport, _) = agentcore(|_| Ok(refusal(403, "AccessDeniedException")));
    let denied = transport.stop(&background(), "session", None).await;
    assert_failure(&denied, TransportFailure::rejected(Code::ProviderDenied));
}

/// AgentCore processes one stop for each token: a repeated stop of one execution is one request, and the stop of the
/// next execution in the session another.
#[tokio::test]
async fn each_use_of_a_shared_session_is_stopped_with_its_own_token() {
    let shared = change_session("project", "request-1");
    let session = shared.clone();
    let (transport, requests) = agentcore(move |_| Ok(in_session(&session, "{}".to_owned())));
    for execution in ["execution-1", "execution-1", "execution-2"] {
        transport.stop(&background(), &shared, Some(execution)).await.unwrap();
    }
    transport.stop(&background(), &shared, None).await.unwrap();
    let tokens: Vec<String> = locked(&requests)
        .iter()
        .map(|request| jsjson::parse_bytes(request.body()).unwrap().as_object().unwrap().text("clientToken"))
        .collect();
    let [first, again, next, whole] = &tokens[..] else { panic!("{tokens:?}") };
    assert_eq!(first, again);
    assert!(next != first && whole != first && whole != next, "{tokens:?}");
}

#[test]
fn the_target_must_name_a_runtime_a_qualifier_and_an_image() {
    let config = silent();
    let with = |arn: &str, qualifier: &str, revision: &str| Target {
        arn: arn.to_owned(),
        qualifier: qualifier.to_owned(),
        revision: revision.to_owned(),
    };
    let arn = &*target().arn;
    let refused = [
        with("arn:aws:lambda:us-east-1:123456789012:function:x", "live", IMAGE_REVISION),
        with(&format!("{arn}/runtime-endpoint/DEFAULT"), "live", IMAGE_REVISION),
        with(&format!("{arn}\n"), "live", IMAGE_REVISION),
        with(arn, "", IMAGE_REVISION),
        with(arn, "live", &format!("A{}", &IMAGE_REVISION[1..])),
        with(arn, "live", &IMAGE_REVISION[1..]),
    ];
    for target in refused {
        assert_code(&AwsTransport::new(target.clone(), &config), Code::NotReady);
    }
    for arn in [
        "arn:aws-cn:bedrock-agentcore:cn-north-1:123456789012:runtime/milo",
        "arn:aws-us-gov:bedrock-agentcore:us-gov-west-1:123456789012:runtime/milo-code_1",
    ] {
        assert!(AwsTransport::new(with(arn, "q", IMAGE_REVISION), &config).is_ok());
    }
}
