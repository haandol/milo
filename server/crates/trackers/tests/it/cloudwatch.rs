//! The adapter's own SDK client, whose requests a function answers in the protocol the service speaks, Smithy RPC v2 with
//! CBOR bodies.

use std::sync::{Arc, Mutex};

use awsconf::{Credentials, SharedCredentialsProvider};
use base::{Result, err};
use bytes::Bytes;
use connectors::providerhttp::Client;
use cruntime::EventKind;
use cstore::{EventConnection, EventProvider};
use domain::{Code, code_of};
use events::{Connector, Credential, PollOptions, PollResult, Port};
use http::{Request, Response};
use trackers::Cloudwatch;

use crate::fake::{AT, code, ctx, time};

const ORIGIN: &str = "https://monitoring.us-east-1.amazonaws.com";

/// A value of an answer.
#[derive(Clone)]
enum Cbor {
    Text(String),
    /// Milliseconds since the epoch.
    Time(f64),
    List(Vec<Cbor>),
    Map(Vec<(&'static str, Cbor)>),
}

impl From<&str> for Cbor {
    fn from(text: &str) -> Cbor {
        Cbor::Text(text.into())
    }
}

impl Cbor {
    fn write(&self, out: &mut Vec<u8>) {
        let head = |kind: u8, length: usize| match u8::try_from(length).unwrap() {
            short @ 0..24 => vec![kind << 5 | short],
            long => vec![kind << 5 | 24, long],
        };
        match self {
            Cbor::Text(text) => {
                out.extend(head(3, text.len()));
                out.extend(text.as_bytes());
            }
            Cbor::Time(time) => {
                const EPOCH_AS_F64: [u8; 2] = [0xc1, 0xfb];
                out.extend(EPOCH_AS_F64);
                out.extend((time / 1000.0).to_be_bytes());
            }
            Cbor::List(items) => {
                out.extend(head(4, items.len()));
                items.iter().for_each(|item| item.write(out));
            }
            Cbor::Map(members) => {
                out.extend(head(5, members.len()));
                for (name, member) in members {
                    Cbor::from(*name).write(out);
                    member.write(out);
                }
            }
        }
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write(&mut out);
        out
    }
}

/// Whether a request's body holds these values one after the other.
fn holds(request: &Request<Bytes>, values: &[&str]) -> bool {
    let values: Vec<u8> = values.iter().flat_map(|text| Cbor::from(*text).bytes()).collect();
    request.body().windows(values.len()).any(|body| body == values)
}

fn alarm(state: &str, reason: &str) -> Vec<(&'static str, Cbor)> {
    vec![
        ("AlarmArn", "arn:aws:cloudwatch:us-east-1:000000000000:alarm:orders".into()),
        ("AlarmName", "orders".into()),
        ("StateValue", state.into()),
        ("StateReason", reason.into()),
        ("StateUpdatedTimestamp", Cbor::Time(time(AT))),
        ("StateTransitionedTimestamp", Cbor::Time(time(AT))),
    ]
}

fn metric(alarms: &[Vec<(&'static str, Cbor)>]) -> Vec<(&'static str, Cbor)> {
    vec![("MetricAlarms", Cbor::List(alarms.iter().cloned().map(Cbor::Map).collect()))]
}

/// CloudWatch as a function of the requests it gets.
struct Alarms {
    connector: Connector,
    connection: EventConnection,
    credential: Credential,
    requests: Arc<Mutex<Vec<Request<Bytes>>>>,
}

/// CloudWatch, which answers these members, or with None a refusal.
fn cloudwatch(
    answers: impl Fn(&Request<Bytes>) -> Option<Vec<(&'static str, Cbor)>> + Send + Sync + 'static,
) -> Alarms {
    at_origin(ORIGIN, answers)
}

/// The same behind another origin the server allows.
fn at_origin(
    origin: &str,
    answers: impl Fn(&Request<Bytes>) -> Option<Vec<(&'static str, Cbor)>> + Send + Sync + 'static,
) -> Alarms {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = requests.clone();
    let http_client = awsconf::http_client(move |request: Request<Bytes>| {
        let members = answers(&request);
        seen.lock().unwrap().push(request);
        let status = if members.is_some() { 200 } else { 400 };
        let refusal = || vec![("__type", "raw provider text".into())];
        let body = Cbor::Map(members.unwrap_or_else(refusal)).bytes();
        let answer = Response::builder().status(status).header("smithy-protocol", "rpc-v2-cbor");
        let answer = answer.header("content-type", "application/cbor").body(Bytes::from(body).into());
        std::future::ready(Ok(answer.unwrap()))
    });
    let own = SharedCredentialsProvider::new(Credentials::new("milos-own", "secret", None, None, "test"));
    // The SDK has a client of its own.
    let unused = |_: Request<Bytes>| std::future::ready(Err(httpc::Error::unsent(err!("not used"))));
    let http = Client::new(Arc::new(unused), vec![origin.into()], false);
    let connection = EventConnection {
        origin: origin.into(),
        scope: "orders".into(),
        ..EventConnection::new(EventProvider::Cloudwatch)
    };
    let token = r#"{"accessKeyId":"synthetic","secretAccessKey":"synthetic-secret"}"#;
    Alarms {
        connector: Connector::new(Arc::new(http), vec![Box::new(Cloudwatch::with(http_client, own))]).unwrap(),
        connection,
        credential: Credential { token: token.into(), username: None },
        requests,
    }
}

impl Alarms {
    async fn poll(&self) -> Result<PollResult> {
        let options = PollOptions { now: time("2026-12-01T00:00:00.000Z") as i64, timeout_ms: None };
        self.connector.poll(&ctx(), &self.connection, &self.credential, options).await
    }

    fn requests(&self) -> Vec<Request<Bytes>> {
        std::mem::take(&mut self.requests.lock().unwrap())
    }
}

fn authorization(request: &Request<Bytes>) -> &str {
    request.headers()["authorization"].to_str().unwrap()
}

#[tokio::test]
async fn an_alarms_revision_is_its_transition_time_so_an_update_of_the_reason_is_the_same_event() {
    let with = |reason: &str, name: &str, value: Option<Cbor>| {
        let mut alarm = alarm("ALARM", reason);
        alarm.retain(|(member, _)| *member != name);
        alarm.extend(value.map(|value| ("StateUpdatedTimestamp", value)));
        cloudwatch(move |_| Some(metric(&[alarm.clone()])))
    };
    let first = with("First reason", "", None).poll().await.unwrap();
    let later = Cbor::Time(time(AT) + 60_000.0);
    let updated = with("Updated evaluation", "StateUpdatedTimestamp", Some(later)).poll().await.unwrap();
    let revision = |polled: &PollResult| polled.events[0].revision.clone();
    assert_eq!((revision(&first), revision(&updated)), (AT.into(), AT.into()));
    assert_eq!(updated.events[0].body, "Updated evaluation");
    let without = with("First reason", "StateTransitionedTimestamp", None);
    assert_eq!(code(without.poll().await), Code::ProviderUnavailable);
}

#[tokio::test]
async fn an_alarm_in_alarm_and_one_that_is_ok_again_are_read_and_one_without_data_is_not() {
    for (state, kind) in [("ALARM", EventKind::Alarm), ("OK", EventKind::Recovered)] {
        let alarms = [alarm(state, "Synthetic reason"), alarm("INSUFFICIENT_DATA", "")];
        let cloudwatch = cloudwatch(move |_| Some(metric(&alarms)));
        let polled = cloudwatch.poll().await.unwrap();
        let [event] = &polled.events[..] else { panic!("one event: {}", polled.events.len()) };
        assert_eq!((event.kind, event.title.as_str(), event.body.as_str()), (kind, "orders", "Synthetic reason"));
        assert_eq!(event.object_id, "arn:aws:cloudwatch:us-east-1:000000000000:alarm:orders");
        assert!(event.ticket.is_none() && event.url.is_none());
    }
}

#[tokio::test]
async fn every_page_of_metric_and_composite_alarms_of_the_scopes_prefix_is_read_with_the_connections_key() {
    let cloudwatch = cloudwatch(|request| {
        if holds(request, &["NextToken", "page-2"]) {
            return Some(vec![("CompositeAlarms", Cbor::List(vec![Cbor::Map(alarm("OK", "composite"))]))]);
        }
        let mut page = metric(&[alarm("ALARM", "metric")]);
        page.push(("NextToken", "page-2".into()));
        Some(page)
    });
    let polled = cloudwatch.poll().await.unwrap();
    let reasons: Vec<&str> = polled.events.iter().map(|event| event.body.as_str()).collect();
    assert_eq!(reasons, ["metric", "composite"]);
    let requests = cloudwatch.requests();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert!(request.uri().path().ends_with("/operation/DescribeAlarms"));
        assert_eq!(request.uri().host(), Some("monitoring.us-east-1.amazonaws.com"));
        assert!(authorization(request).contains("Credential=synthetic/"));
        assert!(holds(request, &["AlarmNamePrefix", "orders"]));
        assert!(holds(request, &["MetricAlarm", "CompositeAlarm"]));
        let hundred = [&Cbor::from("MaxRecords").bytes()[..], &[0x18, 100]].concat();
        assert!(request.body().windows(hundred.len()).any(|body| body == hundred));
    }
}

#[tokio::test]
async fn a_session_token_is_sent_with_its_key_and_the_word_ambient_uses_milos_own_credentials() {
    let mut cloudwatch = cloudwatch(|_| Some(metric(&[])));
    let key = r#"{"accessKeyId":"synthetic","secretAccessKey":"s","sessionToken":"a-session"}"#;
    for (token, id, session) in [(key, "synthetic", Some("a-session")), ("ambient", "milos-own", None)] {
        cloudwatch.credential.token = token.into();
        cloudwatch.poll().await.unwrap();
        let requests = cloudwatch.requests();
        assert!(authorization(&requests[0]).contains(&format!("Credential={id}/")));
        let sent = requests[0].headers().get("x-amz-security-token").map(|token| token.to_str().unwrap());
        assert_eq!(sent, session);
    }
}

#[tokio::test]
async fn a_token_that_is_no_access_key_is_refused_without_a_request_or_naming_it() {
    let mut cloudwatch = cloudwatch(|_| Some(metric(&[])));
    for (token, expected) in [
        ("hunter2", Code::InternalError),
        ("", Code::InternalError),
        (r#"["hunter2"]"#, Code::InternalError),
        (r#"{"accessKeyId":"hunter2"}"#, Code::InternalError),
        (r#"{"accessKeyId":"hunter2","secretAccessKey":2}"#, Code::InternalError),
        (r#"{"accessKeyId":"a","secretAccessKey":"b","sessionToken":null}"#, Code::InternalError),
        (r#"{"accessKeyId":"a","secretAccessKey":"b","roleArn":"hunter2"}"#, Code::InternalError),
        (r#"{"accessKeyId":"","secretAccessKey":"hunter2"}"#, Code::ProviderUnavailable),
        (r#"{"accessKeyId":"a","secretAccessKey":""}"#, Code::ProviderUnavailable),
    ] {
        cloudwatch.credential.token = token.into();
        let error = cloudwatch.poll().await.unwrap_err();
        assert_eq!(code_of(&error), expected, "{token}");
        assert!(!format!("{error:?} {error}").contains("hunter2"));
    }
    assert!(cloudwatch.requests().is_empty());
}

#[tokio::test]
async fn an_origin_that_is_no_regional_endpoint_is_refused_before_anything_is_sent() {
    for host in [
        "monitoring.amazonaws.com",
        "logs.us-east-1.amazonaws.com",
        "monitoring.us-east-1.amazonaws.com.attacker.example",
        "monitoring.us-east-1.attacker.example",
    ] {
        let cloudwatch = at_origin(&format!("https://{host}"), |_| Some(metric(&[])));
        assert_eq!(code(cloudwatch.poll().await), Code::InvalidInput, "{host}");
        assert!(cloudwatch.requests().is_empty());
    }
    let china = at_origin("https://monitoring.cn-north-1.amazonaws.com.cn", |_| Some(metric(&[])));
    china.poll().await.unwrap();
    assert!(authorization(&china.requests()[0]).contains("/cn-north-1/monitoring/aws4_request"));
}

#[tokio::test]
async fn a_failed_call_is_unavailable_and_nothing_of_the_answer_is_named() {
    let cloudwatch = cloudwatch(|_| None);
    let error = cloudwatch.poll().await.unwrap_err();
    assert_eq!(code_of(&error), Code::ProviderUnavailable);
    assert!(!format!("{error:?}").contains("raw provider text"));
}
