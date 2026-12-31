//! What the exporter sends, when it sends it again, and what it reports.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use http::Request;
use jsjson::Object;
use telemetry::{AgentSpan, Batch, CloudWatch, MESSAGES_MAX_CHARS, Options, Port, Span, SpanKind, otlp_metrics};
use tokio::sync::Semaphore;

use crate::{
    Answer, Call, Endpoint, agent_span, codes, credentials, exporter, point, reporting, resource, respond, span,
};

fn points() -> Batch {
    Batch { points: vec![point()], ..Batch::default() }
}

fn spans(spans: Vec<Span>) -> Batch {
    Batch { spans, ..Batch::default() }
}

fn agent_spans(agent_spans: Vec<AgentSpan>) -> Batch {
    Batch { agent_spans, ..Batch::default() }
}

/// Agent spans that carry both message attributes at their longest, about thirty to a request.
fn message_spans(count: usize) -> Vec<AgentSpan> {
    let messages = "z".repeat(MESSAGES_MAX_CHARS);
    let attributes = Object::new()
        .with("milo.project.id", "project-1")
        .with("gen_ai.input.messages", messages.as_str())
        .with("gen_ai.output.messages", messages.as_str());
    let span =
        |index| AgentSpan { span_id: format!("{index:016x}"), attributes: attributes.clone(), ..agent_span() };
    (0..count).map(span).collect()
}

fn distinct(ids: &[String]) -> usize {
    ids.iter().collect::<BTreeSet<_>>().len()
}

#[tokio::test]
async fn metrics_and_spans_go_to_the_regions_otlp_endpoints_signed() {
    let endpoint = Endpoint::answering(200);
    let telemetry = exporter(endpoint.clone());
    telemetry.emit(Batch { points: vec![point()], spans: vec![span()], ..Batch::default() });
    telemetry.flush().await;
    {
        // The two requests may go at once, so in either order.
        let mut calls = endpoint.calls.lock().unwrap();
        calls.sort_by_key(Call::url);
        let [metrics, traces] = calls.as_slice() else { panic!("{} calls", calls.len()) };
        assert_eq!(metrics.url(), "https://monitoring.ap-northeast-2.amazonaws.com/v1/metrics");
        assert_eq!(traces.url(), "https://xray.ap-northeast-2.amazonaws.com/v1/traces");
        for (call, service) in [(metrics, "monitoring"), (traces, "xray")] {
            let signed =
                format!("AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261123/ap-northeast-2/{service}/aws4_request");
            assert!(call.header("authorization").starts_with(&signed), "{}", call.header("authorization"));
            assert_eq!(call.header("x-amz-security-token"), "session-token");
            assert_eq!(call.header("content-type"), "application/json");
        }
        assert_eq!(metrics.body(), otlp_metrics(&[point()], &resource()).to_json());
    }
    // What was sent has left the queue.
    telemetry.flush().await;
    assert_eq!(endpoint.count(), 2);
    assert!(telemetry.enabled());
    assert_eq!((telemetry.region(), telemetry.namespace()), (Some("ap-northeast-2"), Some("milo")));
}

#[tokio::test]
async fn throttling_and_server_errors_are_tried_again_a_finite_number_of_times() {
    for (endpoint, batch, requests) in [
        (Endpoint::answering(503), points(), 2),
        (Endpoint::answering(429), points(), 2),
        (Endpoint::answering(400), points(), 1),
        (Endpoint::answering(302), points(), 1),
        (Endpoint::unreachable(), spans(vec![span()]), 2),
        (Endpoint::answering(503), agent_spans(vec![agent_span()]), 2),
    ] {
        let telemetry = exporter(endpoint.clone());
        telemetry.emit(batch);
        telemetry.flush().await;
        assert_eq!(endpoint.count(), requests);
        // What was dropped is not sent again.
        telemetry.flush().await;
        assert_eq!(endpoint.count(), requests);
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_is_not_answered_in_time_is_given_up() {
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let silent = move |_: Request<Bytes>| {
        count.fetch_add(1, Ordering::Relaxed);
        std::future::pending()
    };
    let (telemetry, failures) = reporting(Arc::new(silent));
    telemetry.emit(points());
    telemetry.flush().await;
    assert_eq!(asked.load(Ordering::Relaxed), 2);
    assert_eq!(codes(&failures), ["telemetry.dropped metrics.unanswered"]);
}

/// A request the endpoint refuses for good, or that still fails after its attempts, is reported by its signal and status
/// only; a delivered one is not reported.
#[tokio::test]
async fn what_the_endpoint_does_not_take_is_reported_by_status_only() {
    let answering = |status: u16| {
        move |_: &Call, _: usize| -> Answer {
            Some((status, r#"{"message":"rejected for arn:aws:iam::123456789012:role/secret"}"#.to_owned()))
        }
    };
    for (endpoint, batch, want) in [
        (Endpoint::new(answering(400)), points(), vec!["telemetry.rejected metrics.400"]),
        (Endpoint::new(answering(403)), spans(vec![span()]), vec!["telemetry.rejected traces.403"]),
        (Endpoint::new(answering(503)), points(), vec!["telemetry.dropped metrics.503"]),
        (Endpoint::new(answering(429)), spans(vec![span()]), vec!["telemetry.dropped traces.429"]),
        (Endpoint::unreachable(), spans(vec![span()]), vec!["telemetry.dropped traces.unanswered"]),
        (Endpoint::new(answering(200)), Batch { spans: vec![span()], ..points() }, vec![]),
    ] {
        let (telemetry, failures) = reporting(endpoint);
        telemetry.emit(batch);
        telemetry.flush().await;
        assert_eq!(codes(&failures), want);
    }
}

#[tokio::test]
async fn a_report_that_fails_never_reaches_the_sending() {
    let endpoint = Endpoint::answering(400);
    let options = Options {
        client: endpoint.clone(),
        on_failure: Some(Arc::new(|_| panic!("log unavailable"))),
        ..Options::default()
    };
    let telemetry = CloudWatch::new("ap-northeast-2", credentials(), resource(), options);
    telemetry.emit(Batch { spans: vec![span()], ..points() });
    telemetry.flush().await;
    assert_eq!(endpoint.count(), 2);
}

#[tokio::test]
async fn queued_agent_spans_go_in_requests_of_bounded_size() {
    let endpoint = Endpoint::answering(200);
    let telemetry = exporter(endpoint.clone());
    telemetry.emit(agent_spans(message_spans(80)));
    telemetry.flush().await;
    assert!(endpoint.count() > 1);
    assert_eq!(distinct(&endpoint.span_ids()), 80);
    assert_eq!(endpoint.span_ids().len(), 80);
    assert!(endpoint.calls.lock().unwrap().iter().all(|call| call.body().len() < 1_200_000));

    // The queue is bounded by size, not by count: every span of a round of many calls without messages goes.
    let endpoint = Endpoint::answering(200);
    let telemetry = exporter(endpoint.clone());
    let chats = (1..=2_500).map(|index| AgentSpan {
        span_id: format!("{index:016x}"),
        parent_span_id: Some("c".repeat(16)),
        name: "chat fixture-only".to_owned(),
        kind: SpanKind::Client,
        ..agent_span()
    });
    telemetry.emit(agent_spans(std::iter::once(agent_span()).chain(chats).collect()));
    telemetry.flush().await;
    let delivered = endpoint.span_ids();
    assert_eq!((delivered.len(), distinct(&delivered)), (2_501, 2_501));
    assert!(delivered.contains(&"c".repeat(16)));
}

/// The endpoint holds each request until four have arrived, so that sending fewer at once would run into the time limit.
#[tokio::test(start_paused = true)]
async fn a_long_rounds_requests_go_at_once_up_to_their_bound() {
    #[derive(Default)]
    struct Counts {
        arrived: AtomicUsize,
        under_way: AtomicUsize,
        most: AtomicUsize,
        spans: AtomicUsize,
    }
    let counts = Arc::new(Counts::default());
    let gate = Arc::new(Semaphore::new(0));
    let seen = counts.clone();
    let endpoint = move |request: Request<Bytes>| {
        let (seen, gate) = (seen.clone(), gate.clone());
        async move {
            let under_way = seen.under_way.fetch_add(1, Ordering::SeqCst) + 1;
            seen.most.fetch_max(under_way, Ordering::SeqCst);
            if seen.arrived.fetch_add(1, Ordering::SeqCst) + 1 == 4 {
                gate.add_permits(Semaphore::MAX_PERMITS);
            }
            drop(gate.acquire().await);
            seen.under_way.fetch_sub(1, Ordering::SeqCst);
            let call = Call { request };
            if call.url().ends_with("/v1/traces") {
                seen.spans.fetch_add(call.spans().len(), Ordering::SeqCst);
            }
            respond(Some((200, "{}".to_owned())))
        }
    };
    let (telemetry, failures) = reporting(Arc::new(endpoint));
    telemetry.emit(Batch { agent_spans: message_spans(300), ..points() });
    telemetry.flush().await;
    assert_eq!(codes(&failures), [""; 0]);
    assert!(counts.arrived.load(Ordering::SeqCst) >= 8);
    assert_eq!(counts.spans.load(Ordering::SeqCst), 300);
    assert_eq!(counts.most.load(Ordering::SeqCst), 4);
}

/// One span over X-Ray's limit for a span makes it refuse the whole request with 400 or 413. Each half of a refused
/// request is sent again: every other span arrives, and only that one is dropped and reported.
#[tokio::test]
async fn a_refused_request_is_split_so_that_one_span_drops_alone() {
    for status in [400, 413] {
        let mut agents = message_spans(9);
        let attributes = Object::new().with("gen_ai.input.messages", "OVERSIZED");
        agents.insert(4, AgentSpan { span_id: "f".repeat(16), attributes, ..agent_span() });
        let executions = (0..3).map(|index| Span { span_id: format!("e{index:015x}"), ..span() });
        let refuses = |call: &Call| call.body().contains("OVERSIZED");
        let endpoint = Endpoint::new(move |call, _| {
            let refused = (status, r#"{"message":"span exceeds 200 KB"}"#.to_owned());
            Some(if refuses(call) { refused } else { (200, "{}".to_owned()) })
        });
        let (telemetry, failures) = reporting(endpoint.clone());
        telemetry.emit(Batch { spans: executions.collect(), agent_spans: agents, ..Batch::default() });
        telemetry.flush().await;

        let calls = endpoint.calls.lock().unwrap();
        let delivered: Vec<String> = calls
            .iter()
            .filter(|call| !refuses(call))
            .flat_map(Call::spans)
            .map(|span| span.text("spanId"))
            .collect();
        assert_eq!((delivered.len(), distinct(&delivered)), (12, 12), "{delivered:?}");
        assert!(!delivered.contains(&"f".repeat(16)));
        assert_eq!(codes(&failures), [format!("telemetry.rejected traces.{status}")]);
        assert!(calls.len() <= 32, "{} requests", calls.len());
    }
}

#[tokio::test]
async fn an_endpoint_that_refuses_every_span_is_asked_a_bounded_number_of_times() {
    let many: Vec<Span> = (0..5_000).map(|index| Span { span_id: format!("{index:016x}"), ..span() }).collect();
    let refusing = Endpoint::answering(400);
    let telemetry = exporter(refusing.clone());
    telemetry.emit(spans(many.clone()));
    telemetry.flush().await;
    assert!((2..=32).contains(&refusing.count()), "{} requests", refusing.count());

    // A refused request of one span is not sent again.
    let refusing = Endpoint::answering(400);
    let (telemetry, failures) = reporting(refusing.clone());
    telemetry.emit(spans(vec![span()]));
    telemetry.flush().await;
    assert_eq!(refusing.count(), 1);
    assert_eq!(codes(&failures), ["telemetry.rejected traces.400"]);

    // After a server error the same request is sent again, not split.
    let failing = Endpoint::answering(500);
    let telemetry = exporter(failing.clone());
    telemetry.emit(spans(many[..10].to_vec()));
    telemetry.flush().await;
    assert_eq!(failing.count(), 2);
}

#[tokio::test]
async fn a_flush_while_one_runs_waits_for_it() {
    let (arrived, release) = (Arc::new(Semaphore::new(0)), Arc::new(Semaphore::new(0)));
    let requests = Arc::new(AtomicUsize::new(0));
    let (arrives, released, count) = (arrived.clone(), release.clone(), requests.clone());
    let slow = move |_: Request<Bytes>| {
        count.fetch_add(1, Ordering::SeqCst);
        arrives.add_permits(1);
        let released = released.clone();
        async move {
            drop(released.acquire().await);
            respond(Some((200, "{}".to_owned())))
        }
    };
    let telemetry = Arc::new(exporter(Arc::new(slow)));
    telemetry.emit(points());
    let flush = |telemetry: Arc<CloudWatch>| tokio::spawn(async move { telemetry.flush().await });
    let first = flush(telemetry.clone());
    drop(arrived.acquire().await);
    let second = flush(telemetry.clone());
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert!(!first.is_finished() && !second.is_finished());
    release.add_permits(1);
    first.await.unwrap();
    second.await.unwrap();
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_installation_without_telemetry_sends_nothing_and_knows_no_value() {
    let disabled: Arc<dyn Port> = Arc::new(telemetry::Disabled);
    disabled.emit(points());
    disabled.flush().await;
    assert!(!disabled.enabled());
    assert_eq!((disabled.region(), disabled.namespace()), (None, None));
    let unknown = telemetry::Value::Unknown(telemetry::DISABLED_REASON.to_owned());
    assert_eq!(disabled.query(&ctx::Ctx::background(), "sum(up)").await, unknown);
}
