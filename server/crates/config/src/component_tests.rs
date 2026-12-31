use std::sync::{Arc, Mutex};

use artifacts::Artifacts;
use base::Result;
use ctx::Ctx;
use domain::Code;
use platform::{DEFAULT_CONCURRENCY, DEFAULT_DAILY_TOKEN_LIMIT, LogKeys};
use ports::{Lifecycle, Runner};
use rules::telemetry::AlarmMetric;
use storetest::Table;
use telemetry::Component;

use crate::component::assemble;
use crate::settings_tests::{ARN, REVISION, Records, TOKEN, code, environment, settings};
use crate::{Options, Platform};

/// What a component wrote.
type Written = Arc<Mutex<String>>;

fn options(component: Component, is_controller: bool) -> (Options, Written) {
    let written = Written::default();
    let output = written.clone();
    let output = Arc::new(move |line: &str| output.lock().unwrap().push_str(line));
    (Options { component, is_controller, output }, written)
}

/// A component assembled over the table with these variables besides those of its runtime.
async fn assembled(
    table: &Table,
    is_production: bool,
    variables: &[(&str, &str)],
    options: Options,
) -> Result<Platform> {
    let directory = tempfile::tempdir().unwrap();
    let settings = settings(is_production, directory.path());
    let runtime: &[(&str, &str)] = if is_production {
        &[("MILO_RUNTIME_ARN", ARN), ("MILO_RUNTIME_QUALIFIER", "live"), ("MILO_RUNTIME_REVISION", REVISION)]
    } else {
        &[("MILO_RUNTIME_CONTROL_TOKEN", TOKEN)]
    };
    let environment = environment(&[runtime, variables].concat());
    let bucket = &settings.artifacts;
    let artifacts = Arc::new(Artifacts::new(&bucket.bucket, &bucket.aws, bucket.options.clone())?);
    let (store, records) = (apitest::store(table), Arc::new(Records::default()));
    assemble(&Ctx::background(), &environment, settings, store, artifacts, records, options).await
}

/// The conductor steps are fenced per run and the API admits nothing by itself, so only the controller checks a lease. All
/// write the operational log: the API's cancellations and clean-ups end runs too, whose cost lines every path has to write.
#[tokio::test]
async fn only_the_controller_checks_its_lease_and_every_component_logs() {
    let Some(table) = Table::create().await else { return };
    let ctx = Ctx::background();
    for (component, is_controller) in
        [(Component::Api, false), (Component::Dispatcher, true), (Component::ConductorStep, false)]
    {
        let (options, written) = options(component, is_controller);
        let platform = assembled(&table, false, &[], options).await.unwrap();
        let context = &platform.services.context;
        // No lease is held.
        let expected = is_controller.then_some(Code::NotReady);
        assert_eq!(code(context.check_control(&ctx).await), expected, "{component:?}");
        platform.store.set_lease_guard(Some(store::guard(|_| async { Ok(()) })));
        assert_eq!(code(context.check_control(&ctx).await), None, "{component:?}");

        assert!(context.logging());
        context.log(
            "run.started",
            LogKeys { run_id: Some("run-1"), code: Some("the run's title"), ..LogKeys::default() },
        );
        let written = std::mem::take(&mut *written.lock().unwrap());
        assert!(written.starts_with(r#"{"log":"milo_operations","event":"run.started","at":"#), "{written}");
        assert!(written.ends_with("}\n") && !written.contains("title"), "{written}");
        assert!(!context.telemetry.enabled() && !context.alarm_metrics.enabled());
        assert_eq!(platform.public_url, "http://127.0.0.1:4310");
        platform.close(&ctx).await.unwrap();
    }
}

#[tokio::test]
async fn the_operators_settings_reach_the_services() {
    let Some(table) = Table::create().await else { return };
    let unset = assembled(&table, false, &[], options(Component::Api, false).0).await.unwrap();
    let context = &unset.services.context;
    assert_eq!((context.concurrency, context.daily_token_limit), (DEFAULT_CONCURRENCY, DEFAULT_DAILY_TOKEN_LIMIT));
    assert_eq!((context.canary_project.as_deref(), &*context.namespace), (None, "milo"));
    assert_eq!(context.prices, Default::default());
    assert_eq!(context.origins, ["https://api.github.com", "https://api.linear.app"]);

    let set = [
        ("MILO_CONCURRENCY", "7"),
        ("MILO_DAILY_TOKEN_LIMIT", "1000000"),
        ("MILO_CANARY_PROJECT", " project-1 "),
        ("MILO_NAMESPACE", "milo-dev"),
        ("MILO_OUTPUT_TOKEN_PRICE", "10"),
        ("MILO_PROVIDER_ORIGINS", "https://jira.example"),
    ];
    let set = assembled(&table, false, &set, options(Component::Dispatcher, true).0).await.unwrap();
    let context = &set.services.context;
    assert_eq!((context.concurrency, context.daily_token_limit), (7, 1_000_000.0));
    assert_eq!((context.canary_project.as_deref(), &*context.namespace), (Some("project-1"), "milo-dev"));
    assert_eq!(context.prices.output_per_million, Some(10.0));
    assert_eq!(context.origins, ["https://jira.example"]);

    let blank = assembled(&table, false, &[("MILO_CANARY_PROJECT", "  ")], options(Component::Api, false).0);
    assert_eq!(blank.await.unwrap().services.context.canary_project, None);
    for (name, value) in [
        ("MILO_CONCURRENCY", "0"),
        ("MILO_CONCURRENCY", "51"),
        ("MILO_CONCURRENCY", "2.5"),
        ("MILO_CONCURRENCY", "many"),
        ("MILO_DAILY_TOKEN_LIMIT", "0"),
        ("MILO_DAILY_TOKEN_LIMIT", "1000000000001"),
        ("MILO_DAILY_TOKEN_LIMIT", "2.5"),
        ("MILO_OUTPUT_TOKEN_PRICE", "-1"),
        ("MILO_PROVIDER_ORIGINS", "api.github.com"),
        ("MILO_PUBLIC_URL", "127.0.0.1"),
        ("MILO_RUNTIME_REVISION", "none"),
    ] {
        let refused = assembled(&table, false, &[(name, value)], options(Component::Api, false).0).await;
        assert!(refused.is_err(), "{name}={value}");
    }
}

/// Production is reached over https only and has no default address.
#[tokio::test]
async fn production_exports_as_its_component_and_writes_alarm_metrics_to_its_own_log() {
    let Some(table) = Table::create().await else { return };
    let plain = [("MILO_PUBLIC_URL", "http://milo.example")];
    for refused in [&[], plain.as_slice()] {
        let refused = assembled(&table, true, refused, options(Component::Api, false).0).await;
        assert_eq!(code(refused), Some(Code::NotReady));
    }

    let named = [("MILO_PUBLIC_URL", "https://milo.example"), ("MILO_NAMESPACE", "milo-prod")];
    let (options, written) = options(Component::Dispatcher, true);
    let platform = assembled(&table, true, &named, options).await.unwrap();
    let context = &platform.services.context;
    assert_eq!(platform.public_url, "https://milo.example");
    assert_eq!(context.telemetry.namespace(), Some("milo-prod"));
    context.alarm_metrics.record(&[(AlarmMetric::WorkProgressed, 1.0)], 1.0);
    let line = std::mem::take(&mut *written.lock().unwrap());
    assert!(line.contains(r#""Namespace":"Milo/milo-prod""#) && line.ends_with("}\n"), "{line}");

    // A query that gets no answer is in the same log. Its context is over before any request leaves.
    let (cancelled, cancel) = Ctx::background().with_cancel();
    cancel.cancel();
    context.telemetry.query(&cancelled, r#"sum({"secret-query"})"#).await;
    let line = std::mem::take(&mut *written.lock().unwrap());
    let event = r#"{"log":"milo_operations","event":"telemetry.query_failed","at":"#;
    assert!(line.starts_with(event) && line.ends_with("\"code\":\"query.unanswered\"}\n"), "{line}");
    assert!(!line.contains("secret-query"), "{line}");
}

/// The runner is made before the services whose context decides on its scopes.
#[tokio::test]
async fn the_runner_asks_the_services_for_the_authority_of_its_work() {
    let Some(table) = Table::create().await else { return };
    let platform = assembled(&table, false, &[], options(Component::ConductorStep, false).0).await.unwrap();
    let review = r#"{
        "snapshot": {"sha": "REVISION", "complete": true, "files": []},
        "pull": {"remoteId": "1", "url": "https://example.test/1", "branch": "topic", "baseBranch": "main",
            "headSha": "REVISION", "baseSha": "REVISION", "state": "open", "draft": false, "title": "Fixture",
            "files": [], "complete": true, "labels": [], "checks": [], "approvalsSatisfied": null,
            "protectionSatisfied": null, "conflict": null, "mergeQueued": false},
        "rubric": null, "ontology": null, "request": null, "behaviors": [], "remainingMs": 60000,
        "scope": {"projectId": "project", "actorId": "nobody", "runId": null}
    }"#;
    let review = jsjson::parse(review.replace("REVISION", REVISION)).unwrap();
    let review = review.as_object().unwrap().clone();
    let refused = platform.runner.assess(&Ctx::background(), review, &Lifecycle::default()).await;
    assert_eq!(code(refused), Some(Code::Unauthenticated));
}
