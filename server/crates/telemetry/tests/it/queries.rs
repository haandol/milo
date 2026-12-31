//! Instant PromQL queries and what is said of their answers.

use std::sync::Arc;
use std::time::Duration;

use aws_credential_types::provider::error::CredentialsError;
use aws_credential_types::provider::future;
use awsconf::ProvideCredentials;
use ctx::Ctx;
use telemetry::testing::{PromQl, long_range, ranges};
use telemetry::{CloudWatch, Options, Port, Value};

use crate::{AT, Answer, Endpoint, codes, exporter, recorded, reporting, resource};

fn unknown(reason: &str) -> Value {
    Value::Unknown(reason.to_owned())
}

#[tokio::test]
async fn a_query_answers_a_number_or_why_there_is_none_without_the_providers_text() {
    for case in recorded("answers") {
        let (status, body) = (case.number("status").unwrap() as u16, case.text("body"));
        let answer = body.clone();
        let telemetry = exporter(Endpoint::new(move |_, _| Some((status, answer.clone()))));
        let got = telemetry.query(&Ctx::background(), "sum(up)").await;
        let want = case.object("value").unwrap();
        let want = want.number("value").map_or_else(|| unknown(&want.text("reason")), Value::Known);
        assert_eq!(got, want, "{status} {body}");
        if let Value::Unknown(reason) = got {
            assert!(!reason.contains("arn:aws") && !reason.contains("parse error"), "{reason}");
        }
    }
}

#[tokio::test]
async fn a_query_asks_for_the_value_at_the_exporters_clock() {
    let endpoint = Endpoint::answering(200);
    exporter(endpoint.clone()).query(&Ctx::background(), "sum(up)").await;
    let calls = endpoint.calls.lock().unwrap();
    assert_eq!(
        calls[0].url(),
        format!(
            "https://monitoring.ap-northeast-2.amazonaws.com/api/v1/query?query=sum%28up%29&time={}",
            AT / 1000
        )
    );
    assert!(calls[0].header("authorization").contains("/ap-northeast-2/monitoring/aws4_request"));
}

/// A query without a readable answer is reported by its status only; an answer of a value or of no data is not.
#[tokio::test]
async fn a_query_without_a_readable_answer_is_reported_by_status_only() {
    let answered = |status, body: &str| -> Answer { Some((status, body.to_owned())) };
    for (answer, want) in [
        (
            answered(400, r#"{"status":"error","error":"Range selector 604800000ms exceeds 86400000ms limit"}"#),
            vec!["telemetry.query_failed query.400"],
        ),
        (answered(200, r#"{"status":"error","error":"parse error"}"#), vec!["telemetry.query_failed query.200"]),
        (
            answered(200, r#"{"status":"success","data":{"resultType":"matrix","result":[]}}"#),
            vec!["telemetry.query_failed query.200"],
        ),
        (answered(200, "not json"), vec!["telemetry.query_failed query.200"]),
        (None, vec!["telemetry.query_failed query.unanswered"]),
        (answered(200, r#"{"status":"success","data":{"resultType":"vector","result":[]}}"#), vec![]),
        (answered(200, r#"{"status":"success","data":{"resultType":"scalar","result":[1,"2"]}}"#), vec![]),
    ] {
        let (telemetry, failures) = reporting(Endpoint::new(move |_, _| answer.clone()));
        telemetry.query(&Ctx::background(), "sum(up)").await;
        assert_eq!(codes(&failures), want);
    }
}

#[derive(Debug)]
struct NoCredentials;

impl ProvideCredentials for NoCredentials {
    fn provide_credentials<'a>(&'a self) -> future::ProvideCredentials<'a>
    where
        Self: 'a,
    {
        future::ProvideCredentials::ready(Err(CredentialsError::not_loaded("no credentials")))
    }
}

#[tokio::test]
async fn nothing_is_asked_without_credentials() {
    let endpoint = Endpoint::answering(200);
    let options = Options { client: endpoint.clone(), ..Options::default() };
    let telemetry = CloudWatch::new("ap-northeast-2", NoCredentials, resource(), options);
    let value = telemetry.query(&Ctx::background(), "sum(up)").await;
    assert_eq!(value, unknown("CloudWatch 지표를 조회할 수 없습니다."));
    assert_eq!(endpoint.count(), 0);
}

#[tokio::test]
async fn a_query_ends_with_its_caller() {
    let (ctx, caller) = Ctx::background().with_cancel();
    let telemetry = exporter(Arc::new(move |_| {
        caller.cancel();
        std::future::pending()
    }));
    assert_eq!(telemetry.query(&ctx, "sum(up)").await, unknown("CloudWatch 지표를 조회할 수 없습니다."));
}

#[tokio::test]
async fn the_stand_in_refuses_the_ranges_the_live_service_refuses() {
    let hours = |hours: u64| Duration::from_secs(hours * 3_600);
    assert_eq!(
        ranges("sum(rate(a[1h30m])) + max_over_time(b[7d:1h]) + c[x]"),
        [hours(1) + hours(1) / 2, hours(7 * 24)]
    );
    assert_eq!((long_range("a[1d]"), long_range("a[1d1ms]")), (None, Some(hours(24) + Duration::from_millis(1))));

    let endpoint = Arc::new(PromQl::answering("4.5"));
    let (telemetry, failures) = reporting(endpoint.clone());
    assert_eq!(telemetry.query(&Ctx::background(), "sum(a[1d])").await, Value::Known(4.5));
    let refused = telemetry.query(&Ctx::background(), "sum(a[7d])").await;
    assert_eq!(refused, unknown("CloudWatch 지표 조회가 거절되었습니다 (400)."));
    assert_eq!(codes(&failures), ["telemetry.query_failed query.400"]);
    assert_eq!(endpoint.queries(), ["sum(a[1d])", "sum(a[7d])"]);
}
