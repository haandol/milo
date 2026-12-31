use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ctx::Ctx;
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::aws_double::{Answer, REGION, Service, config};
use crate::observability::{Observability, SPANS, SPANS_WAIT};
use crate::runtime_logs::RuntimeLogs;
use crate::{Data, Failure, Properties, Step};

const ACCOUNT: &str = "123456789012";

/// An account's Region: its log groups, its trace destination and its Omni domains and spaces, all of which are listed one
/// to a page. Every write is recorded in order.
struct Region {
    groups: Vec<String>,
    retention: HashMap<String, i64>,
    destination: Value,
    status: &'static str,
    domains: Vec<Value>,
    spaces: Vec<Value>,
    space_status: &'static str,
    /// How long X-Ray takes to create the spans group once Transaction Search is on; None is forever.
    spans_delay: Option<Duration>,
    spans_from: Option<Instant>,
    policy: Value,
    role: Value,
    /// The call that fails.
    fail: &'static str,
    /// The call whose answer leaves out what it made.
    silent: &'static str,
    writes: Vec<String>,
}

impl Region {
    fn new(groups: &[&str]) -> Region {
        Region {
            groups: groups.iter().map(ToString::to_string).collect(),
            retention: HashMap::new(),
            destination: json!("XRay"),
            status: "ACTIVE",
            domains: Vec::new(),
            spaces: Vec::new(),
            space_status: "ACTIVE",
            spans_delay: Some(Duration::ZERO),
            spans_from: None,
            policy: Value::Null,
            role: Value::Null,
            fail: "",
            silent: "",
            writes: Vec::new(),
        }
    }

    /// A Region in which another system uses Transaction Search and Omni already.
    fn shared(groups: &[&str]) -> Region {
        Region {
            destination: json!("CloudWatchLogs"),
            domains: vec![
                json!({ "domainId": "d-elsewhere", "region": "us-west-2" }),
                json!({ "domainId": "d-shared", "region": REGION }),
                json!({ "domainId": "d-second", "region": REGION }),
            ],
            spaces: vec![
                json!({ "spaceId": "s-other", "region": REGION, "ownerAccountId": "999999999999" }),
                json!({ "spaceId": "s-shared", "name": "team", "spaceArn": "arn:shared", "region": REGION,
                    "ownerAccountId": ACCOUNT }),
            ],
            ..Region::new(groups)
        }
    }
}

/// The page of `items` that `token` names, one item long.
fn page(items: &[Value], member: &str, token: &Value) -> Value {
    let index = token.as_str().map_or(0, |token| token.parse().unwrap());
    let mut page = json!({ member: items.get(index).map_or_else(Vec::new, |item| vec![item.clone()]) });
    if index + 1 < items.len() {
        page["nextToken"] = json!((index + 1).to_string());
    }
    page
}

impl Service for Region {
    fn call(&mut self, operation: &str, input: &Value) -> Answer {
        let text = |name: &str| input[name].as_str().unwrap().to_owned();
        if self.spans_from.is_some_and(|from| from <= Instant::now()) {
            self.groups.push(SPANS.to_owned());
            self.spans_from = None;
        }
        let (write, output) = match operation {
            "DescribeLogGroups" => {
                let prefix = text("logGroupNamePrefix");
                let found: Vec<Value> = self
                    .groups
                    .iter()
                    .filter(|name| name.starts_with(&prefix))
                    .map(|name| match self.retention.get(name) {
                        Some(days) => json!({ "logGroupName": name, "retentionInDays": days }),
                        None => json!({ "logGroupName": name }),
                    })
                    .collect();
                return Ok(page(&found, "logGroups", &input["nextToken"]));
            }
            "GetTraceSegmentDestination" => {
                return Ok(json!({ "Destination": self.destination, "Status": self.status }));
            }
            "ListDomains" => return Ok(page(&self.domains, "items", &input["nextToken"])),
            "GetDomain" => return Ok(json!({ "domain": { "status": "ACTIVE" } })),
            "ListSpaces" => return Ok(page(&self.spaces, "items", &input["nextToken"])),
            "GetSpace" => return Ok(json!({ "space": { "status": self.space_status } })),
            "CreateLogGroup" => {
                let name = text("logGroupName");
                if self.groups.contains(&name) {
                    return Err("ResourceAlreadyExistsException");
                }
                self.groups.push(name.clone());
                (format!("create {name}"), json!({}))
            }
            "PutRetentionPolicy" => {
                let name = text("logGroupName");
                self.retention.insert(name.clone(), input["retentionInDays"].as_i64().unwrap());
                (format!("retain {name}"), json!({}))
            }
            "PutResourcePolicy" => {
                self.policy = serde_json::from_str(&text("policyDocument")).unwrap();
                (format!("policy {}", text("policyName")), json!({}))
            }
            "UpdateTraceSegmentDestination" => {
                self.destination = input["Destination"].clone();
                if !self.groups.iter().any(|name| name == SPANS) {
                    self.spans_from = self.spans_delay.map(|delay| Instant::now() + delay);
                }
                ("search on".to_owned(), json!({}))
            }
            "UpdateIndexingRule" => {
                assert_eq!(input["Name"], "Default");
                assert_eq!(input["Rule"]["Probabilistic"]["DesiredSamplingPercentage"].as_f64(), Some(1.0));
                ("index".to_owned(), json!({}))
            }
            "CreateDomain" => {
                assert_eq!(input["identityProviders"], json!(["IAM"]));
                (format!("domain {}", text("name")), json!({ "domain": { "domainId": "d-new" } }))
            }
            "CreateSpace" => {
                self.role = input["dataAccessRoleArn"].clone();
                let space = json!({ "spaceId": "s-new", "name": input["name"], "spaceArn": "arn:new" });
                (format!("space {} in {}", text("name"), text("domainId")), json!({ "space": space }))
            }
            other => panic!("the step called {other}"),
        };
        self.writes.push(write);
        match operation {
            _ if self.fail == operation => Err("AccessDeniedException"),
            _ if self.silent == operation => Ok(json!({})),
            _ => Ok(output),
        }
    }
}

/// Runs the step in the Region, at most for `time`.
async fn ensure_within(region: Region, time: Option<Duration>) -> (Result<Data, Failure>, Region) {
    let region = Arc::new(Mutex::new(region));
    let properties = Properties::from_iter([
        ("spaceName", "milo"),
        ("domainName", "milo-domain"),
        ("dataAccessRoleArn", "role"),
        ("account", ACCOUNT),
        ("partition", "aws"),
    ]);
    let ctx = time.map_or_else(Ctx::background, |time| Ctx::background().with_timeout(time));
    let ensured = Observability::new(&config(&region)).ensure(&ctx, &properties).await;
    (ensured, Arc::into_inner(region).unwrap().into_inner().unwrap())
}

async fn ensure(region: Region) -> (Result<Data, Failure>, Region) {
    ensure_within(region, None).await
}

fn expect(data: Result<Data, Failure>, expected: &[(&str, &str)]) {
    let data = data.unwrap();
    for (name, value) in expected {
        assert_eq!(data.get(name).map(String::as_str), Some(*value), "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_empty_region_gets_its_shared_observability() {
    let delay = Some(Duration::from_secs(15));
    let (data, region) = ensure(Region { spans_delay: delay, ..Region::new(&[]) }).await;
    let expected = [
        ("SpansCreated", "true"),
        ("SpansRetentionInDays", "90"),
        ("TransactionSearchEnabled", "true"),
        ("DomainId", "d-new"),
        ("DomainCreated", "true"),
        ("SpaceId", "s-new"),
        ("SpaceName", "milo"),
        ("SpaceArn", "arn:new"),
        ("SpaceCreated", "true"),
    ];
    assert_eq!(data.as_ref().unwrap().len(), expected.len());
    expect(data, &expected);
    let writes = [
        "policy MiloTransactionSearch",
        "search on",
        "index",
        "retain aws/spans",
        "domain milo-domain",
        "space milo in d-new",
    ];
    assert_eq!(region.writes, writes);
    assert_eq!(region.retention[SPANS], 90);
    assert_eq!(region.role, "role");
    // Only X-Ray, and only for this account.
    let policy = json!({
        "Version": "2012-10-17",
        "Statement": [{
            "Sid": "TransactionSearchXRayAccess",
            "Effect": "Allow",
            "Principal": { "Service": "xray.amazonaws.com" },
            "Action": "logs:PutLogEvents",
            "Resource": [
                "arn:aws:logs:ap-northeast-1:123456789012:log-group:aws/spans:*",
                "arn:aws:logs:ap-northeast-1:123456789012:log-group:/aws/application-signals/data:*",
            ],
            "Condition": {
                "ArnLike": { "aws:SourceArn": "arn:aws:xray:ap-northeast-1:123456789012:*" },
                "StringEquals": { "aws:SourceAccount": "123456789012" },
            },
        }],
    });
    assert_eq!(region.policy, policy);
}

#[tokio::test(start_paused = true)]
async fn what_another_system_made_is_used_unchanged() {
    for (retention, days) in [("30", Some(30)), ("never", None)] {
        let mut region = Region::shared(&[SPANS, "aws/spans-archive"]);
        region.retention.extend(days.map(|days| (SPANS.to_owned(), days)));
        let (data, region) = ensure(region).await;
        let expected = [
            ("SpansCreated", "false"),
            ("SpansRetentionInDays", retention),
            ("TransactionSearchEnabled", "false"),
            ("DomainId", "d-shared"),
            ("DomainCreated", "false"),
            ("SpaceId", "s-shared"),
            ("SpaceName", "team"),
            ("SpaceArn", "arn:shared"),
            ("SpaceCreated", "false"),
        ];
        expect(data, &expected);
        assert!(region.writes.is_empty(), "{:?}", region.writes);
    }
}

#[tokio::test(start_paused = true)]
async fn a_domain_with_other_accounts_spaces_gets_the_installations_space() {
    let mut region = Region::shared(&[SPANS]);
    region.spaces[1] = json!({ "spaceId": "s-far", "region": "us-west-2", "ownerAccountId": ACCOUNT });
    let (data, region) = ensure(region).await;
    let expected =
        [("DomainId", "d-shared"), ("DomainCreated", "false"), ("SpaceId", "s-new"), ("SpaceCreated", "true")];
    expect(data, &expected);
    assert_eq!(region.writes, ["space milo in d-shared"]);
}

#[tokio::test(start_paused = true)]
async fn a_spans_group_that_was_there_keeps_its_retention() {
    let (data, region) = ensure(Region { destination: json!("XRay"), ..Region::shared(&[SPANS]) }).await;
    let expected =
        [("SpansCreated", "false"), ("SpansRetentionInDays", "never"), ("TransactionSearchEnabled", "true")];
    expect(data, &expected);
    assert!(region.retention.is_empty(), "the retention of someone else's group was changed");
}

#[tokio::test(start_paused = true)]
async fn a_failed_transaction_search_is_turned_on_again() {
    let (data, _) = ensure(Region { status: "FAILED", ..Region::shared(&[SPANS]) }).await;
    expect(data, &[("TransactionSearchEnabled", "true")]);
}

#[tokio::test(start_paused = true)]
async fn a_missing_spans_group_is_reported_when_transaction_search_was_on_already() {
    let (data, region) = ensure(Region { status: "PENDING", ..Region::shared(&[]) }).await;
    let expected =
        [("SpansCreated", "false"), ("SpansRetentionInDays", "missing"), ("TransactionSearchEnabled", "false")];
    expect(data, &expected);
    assert!(region.writes.is_empty(), "{:?}", region.writes);
}

#[tokio::test(start_paused = true)]
async fn a_spans_group_that_never_appears_is_reported_missing() {
    let started = Instant::now();
    let region = Region { destination: json!("XRay"), spans_delay: None, ..Region::shared(&[]) };
    let (data, _) = ensure(region).await;
    expect(data, &[("SpansCreated", "true"), ("SpansRetentionInDays", "missing")]);
    assert_eq!(started.elapsed(), SPANS_WAIT);
}

#[tokio::test(start_paused = true)]
async fn a_space_that_does_not_become_active_fails_the_step() {
    for (space_status, waits) in [("CREATE_FAILED", 0), ("DELETING", 0), ("CREATING", 9 * 60 + 5)] {
        let started = Instant::now();
        let (data, _) = ensure(Region { space_status, ..Region::shared(&[SPANS]) }).await;
        assert_eq!(data.unwrap_err().to_string(), "NotActive", "{space_status}");
        assert_eq!(started.elapsed(), Duration::from_secs(waits), "{space_status}");
    }
    // The waits end half a minute before a function of two minutes does, whose last five seconds are not the step's.
    let started = Instant::now();
    let region = Region { space_status: "CREATING", ..Region::shared(&[SPANS]) };
    let (data, _) = ensure_within(region, Some(Duration::from_secs(115))).await;
    assert_eq!(data.unwrap_err().to_string(), "NotActive");
    assert_eq!(started.elapsed(), Duration::from_secs(95));
}

#[tokio::test(start_paused = true)]
async fn a_domain_or_a_space_that_was_made_without_an_id_fails_the_step() {
    for (silent, failure) in [("CreateDomain", "MissingDomain"), ("CreateSpace", "MissingSpace")] {
        let (data, region) = ensure(Region { silent, ..Region::new(&[SPANS]) }).await;
        assert_eq!(data.unwrap_err().to_string(), failure);
        let made = region.writes.last().unwrap();
        assert!(made.starts_with(&silent.to_lowercase()["create".len()..]), "{made}");
    }
}

#[tokio::test(start_paused = true)]
async fn transaction_search_stays_off_without_its_policy() {
    let (data, region) = ensure(Region { fail: "PutResourcePolicy", ..Region::new(&[SPANS]) }).await;
    assert_eq!(data.unwrap_err().to_string(), "AccessDeniedException");
    assert_eq!(region.writes, ["policy MiloTransactionSearch"]);
}

const RUNTIME: &str = "/aws/bedrock-agentcore/runtimes/milo_code-AbCdEf1234-";

async fn keep_logs(region: &Arc<Mutex<Region>>, properties: [(&str, &str); 3]) -> Result<Data, Failure> {
    RuntimeLogs::new(&config(region)).ensure(&Ctx::background(), &Properties::from_iter(properties)).await
}

#[tokio::test]
async fn every_log_group_of_the_runtime_is_kept_for_the_retention() {
    let [default, canary, kept] = ["DEFAULT", "canary", "kept"].map(|endpoint| format!("{RUNTIME}{endpoint}"));
    let other = "/aws/bedrock-agentcore/runtimes/other_code-Zz9-DEFAULT";
    let mut region = Region::new(&[other, &canary, &kept]);
    region.retention.insert(kept.clone(), 30);
    let region = Arc::new(Mutex::new(region));
    let properties = [("prefix", RUNTIME), ("defaultGroup", &default), ("retentionInDays", "30")];
    let expected = Data::from([("LogGroups", "3".to_owned()), ("RetentionInDays", "30".to_owned())]);
    assert_eq!(keep_logs(&region, properties).await.unwrap(), expected);
    let writes = std::mem::take(&mut region.lock().unwrap().writes);
    assert_eq!(writes, [format!("create {default}"), format!("retain {canary}"), format!("retain {default}")]);
    // A second run finds the group there and changes nothing.
    assert_eq!(keep_logs(&region, properties).await.unwrap(), expected);
    assert!(region.lock().unwrap().writes.is_empty());
}

#[tokio::test]
async fn only_the_runtimes_log_groups_are_touched() {
    let default = format!("{RUNTIME}DEFAULT");
    let refused = [
        [("prefix", "/aws/lambda/"), ("defaultGroup", "/aws/lambda/DEFAULT"), ("retentionInDays", "30")],
        [("prefix", RUNTIME), ("defaultGroup", "/aws/lambda/x"), ("retentionInDays", "30")],
        [("prefix", RUNTIME), ("defaultGroup", &default), ("retentionInDays", "")],
        [("prefix", RUNTIME), ("defaultGroup", &default), ("retentionInDays", "a month")],
        [("prefix", ""), ("defaultGroup", &default), ("retentionInDays", "30")],
    ];
    for properties in refused {
        let region = Arc::new(Mutex::new(Region::new(&["/aws/lambda/x"])));
        let refusal = keep_logs(&region, properties).await.unwrap_err();
        assert_eq!(refusal.to_string(), "NotCodeRuntimeLogGroup", "{properties:?}");
        assert!(region.lock().unwrap().writes.is_empty(), "{properties:?}");
    }
}

/// A service that lists a log group and does not say which.
struct Unnamed {
    retained: usize,
}

impl Service for Unnamed {
    fn call(&mut self, operation: &str, _: &Value) -> Answer {
        match operation {
            "DescribeLogGroups" => return Ok(json!({ "logGroups": [{}] })),
            "PutRetentionPolicy" => self.retained += 1,
            _ => {}
        }
        Ok(json!({}))
    }
}

#[tokio::test]
async fn a_log_group_without_a_name_is_not_written_to() {
    let service = Arc::new(Mutex::new(Unnamed { retained: 0 }));
    let default = format!("{RUNTIME}DEFAULT");
    let properties = [("prefix", RUNTIME), ("defaultGroup", &default), ("retentionInDays", "30")];
    let step = RuntimeLogs::new(&config(&service));
    let failure = step.ensure(&Ctx::background(), &Properties::from_iter(properties)).await.unwrap_err();
    assert_eq!(failure.to_string(), "Error");
    assert_eq!(service.lock().unwrap().retained, 0);
}
