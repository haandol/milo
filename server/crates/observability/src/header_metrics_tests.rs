//! The header values and their queries: what each counts, whose metrics it reads, and what a failed read says.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use aws_credential_types::Credentials;
use ctx::Ctx;
use telemetry::testing::{PromQl, ranges};
use telemetry::{Batch, CloudWatch, Component, Options, Port, Resource, Source, Value};

use crate::header_metrics::{header_metrics, is_label, metric_queries};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// The port of an installation of the namespace, over an endpoint that answers as CloudWatch does.
fn cloudwatch(namespace: &str, endpoint: Arc<PromQl>) -> CloudWatch {
    let source = Source { namespace: namespace.to_owned(), environment: "production".to_owned() };
    let options = Options { client: endpoint, now: Arc::new(|| 1_700_000_000_000), ..Options::default() };
    let credentials = Credentials::new("AKIDEXAMPLE", "secret", None, None, "test");
    CloudWatch::new("ap-northeast-1", credentials, Resource { source, component: Component::Api }, options)
}

#[test]
fn every_query_names_the_project_only() {
    let queries = metric_queries("project-1", None);
    let names: Vec<&str> = queries.iter().map(|(name, _)| *name).collect();
    assert_eq!(names, ["inFlight", "awaitingHuman", "merged", "ciFirstPass", "spans"]);
    for (name, promql) in &queries {
        let selectors = promql.matches(r#""milo.project.id"="#).count();
        assert!(selectors > 0, "{name}: {promql}");
        assert_eq!(promql.matches(r#""milo.project.id"="project-1""#).count(), selectors, "{name}: {promql}");
        assert!(!promql.contains("service.namespace"), "{name} names a namespace no port gave: {promql}");
    }
    assert!(queries[2].1.contains("[24h]"), "the merges of a day");
    assert!(queries[3].1.contains(r#""milo.outcome"="passed""#), "the passed first rounds");
}

#[test]
fn the_first_pass_rate_counts_seven_consecutive_days_on_both_sides() {
    let [_, _, _, (_, promql), _] = metric_queries("project-1", None);
    assert_eq!(ranges(&promql), [DAY; 14], "{promql}");
    let (passed, all) = promql.split_once(" / ").expect("a rate");
    assert_eq!(passed.matches(r#""milo.outcome"="passed""#).count(), 7, "{passed}");
    assert!(!all.contains("milo.outcome"), "{all}");
    for side in [passed, all] {
        assert_eq!(side.matches("[1d])").count(), 1, "today: {side}");
        for day in 1..7 {
            assert_eq!(side.matches(&format!("[1d] offset {day}d)")).count(), 1, "{day} days ago: {side}");
        }
    }
    assert!(!promql.contains("offset 7d"), "{promql}");
}

#[tokio::test]
async fn every_query_keeps_the_range_limit_of_cloudwatch() {
    let ctx = &Ctx::background();
    let endpoint = Arc::new(PromQl::answering("0.5"));
    let port = cloudwatch("milo", endpoint.clone());
    let rejected = port.query(ctx, r#"sum(sum_over_time({"milo.runs.first_round"}[7d]))"#).await;
    assert_eq!(rejected, Value::Unknown("CloudWatch 지표 조회가 거절되었습니다 (400).".to_owned()));

    let values = header_metrics(ctx, &port, "project-1").await;
    for (name, value) in values.iter() {
        assert_eq!(value.to_json(), r#"{"value":0.5,"reason":null}"#, "{name}");
    }
    assert_eq!((values.len(), endpoint.queries().len()), (5, 6));
}

#[tokio::test]
async fn two_installations_in_one_account_read_only_their_own_metrics() {
    let endpoint = Arc::new(PromQl::answering("1"));
    header_metrics(&Ctx::background(), &cloudwatch("milo-two", endpoint.clone()), "project-1").await;
    let queries = endpoint.queries();
    assert_eq!(queries.len(), 5);
    for promql in queries {
        let selectors = promql.matches(r#""milo.project.id"="project-1""#).count();
        let own =
            promql.matches(r#""milo.project.id"="project-1","@resource.service.namespace"="milo-two""#).count();
        assert!(
            selectors > 0 && own == selectors,
            "{own} of {selectors} selectors name the installation: {promql}"
        );
    }
}

#[tokio::test]
async fn a_namespace_that_cannot_be_quoted_is_left_out() {
    let endpoint = Arc::new(PromQl::answering("1"));
    header_metrics(&Ctx::background(), &cloudwatch(r#"milo"} or {"x"#, endpoint.clone()), "project-1").await;
    assert_eq!(endpoint.queries().len(), 5);
    assert!(endpoint.queries().iter().all(|promql| !promql.contains("service.namespace")));
}

#[test]
fn only_a_generated_identifier_is_quoted() {
    for text in ["project-1", "7046a53a-167d-4f98-b1c4-5d5ab82d9ee1", "-"] {
        assert!(is_label(text), "{text}");
    }
    for text in ["", "a\"b", "a_b", "a b", "a\n", "프로젝트", "a.b"] {
        assert!(!is_label(text), "{text:?}");
    }
}

/// A port that panics on some queries, with a provider's text.
struct Failing;

#[async_trait]
impl Port for Failing {
    fn enabled(&self) -> bool {
        true
    }

    fn region(&self) -> Option<&str> {
        None
    }

    fn emit(&self, _: Batch) {}

    async fn flush(&self) {}

    async fn query(&self, _: &Ctx, promql: &str) -> Value {
        if promql.contains("awaiting_human") {
            return Value::Known(3.0);
        }
        panic!("provider said: AccessDenied for arn:aws:iam::123:role/secret")
    }
}

#[tokio::test]
async fn a_failed_read_is_unknown_without_the_providers_text_and_leaves_the_others() {
    let values = header_metrics(&Ctx::background(), &Failing, "project-1").await;
    for (name, value) in values.iter() {
        let wanted = match &*name.to_string() {
            "awaitingHuman" => r#"{"value":3,"reason":null}"#,
            _ => r#"{"value":null,"reason":"CloudWatch 지표를 조회할 수 없습니다."}"#,
        };
        assert_eq!(value.to_json(), wanted, "{name}");
    }
}
