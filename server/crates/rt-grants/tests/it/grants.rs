use std::sync::Arc;

use base::system_now;
use base64::Engine;
use cruntime::RuntimeStart;
use domain::Code;
use jsjson::{Object, Value, arr};
use rt_grants::{DevelopmentObjectStore, ObjectKind, Options, key, validate_grants};

use crate::{HOUR, REVISION, Store, digest, one, policy, refusal};

const S3: &str = "https://milo-private.s3.ap-northeast-2.amazonaws.com";

fn accepting(origins: &[&str]) -> Options {
    Options {
        allowed_s3_origins: origins.iter().map(|origin| (*origin).to_owned()).collect(),
        ..Options::default()
    }
}

fn at(now: i64, options: &Options) -> Options {
    Options { now: Arc::new(move || now), ..options.clone() }
}

fn with_field(start: &RuntimeStart, name: &str, value: &str) -> RuntimeStart {
    let mut start = start.clone();
    start.output.fields.set(name, value.to_owned());
    start
}

#[test]
fn a_jobs_objects_have_keys_that_no_other_job_shares() {
    assert_eq!(key("work-001", ObjectKind::Input).unwrap(), "jobs/work-001/input.json");
    assert_eq!(key("work-001", ObjectKind::Output).unwrap(), "jobs/work-001/output.json");
    let long = "a".repeat(129);
    for job in ["", "../sibling", "-first", "a/b", "a.b", "작업", "work\n", long.as_str()] {
        assert_eq!(refusal(key(job, ObjectKind::Input)), Some(Code::InvalidInput), "{job}");
    }
}

/// A start with the grants of an S3 bucket.
async fn s3_start() -> RuntimeStart {
    let mut start = Store::start().await.start;
    start.input.url = format!("{S3}/jobs/work-001/input.json?X-Amz-Signature=fixture");
    start.output.url = format!("{S3}/");
    let conditions = s3_conditions(&start);
    let policy = policy(start.output.expires_at, conditions);
    start.output.fields.set("Policy", policy);
    start
}

fn s3_conditions(start: &RuntimeStart) -> Vec<Value> {
    vec![
        one("bucket", "milo-private"),
        one("key", "jobs/work-001/output.json"),
        arr!["content-length-range", 0, start.output.max_bytes],
    ]
}

#[tokio::test]
async fn only_the_configured_s3_origin_is_accepted() {
    let start = s3_start().await;
    validate_grants(&start, &accepting(&[S3])).unwrap();
    let attacker = format!("{S3}.attacker.example");
    assert_eq!(refusal(validate_grants(&start, &accepting(&[&attacker]))), Some(Code::InvalidInput));
    assert_eq!(refusal(validate_grants(&start, &accepting(&[]))), Some(Code::InvalidInput));
    // An allowed origin is still an S3 bucket's.
    let mut elsewhere = start.clone();
    elsewhere.input.url = "https://objects.example/jobs/work-001/input.json".to_owned();
    let options = accepting(&[S3, "https://objects.example"]);
    assert_eq!(refusal(validate_grants(&elsewhere, &options)), Some(Code::InvalidInput));
}

#[tokio::test]
async fn a_url_that_says_more_than_the_object_is_refused() {
    let start = s3_start().await;
    let host = S3.strip_prefix("https://").unwrap();
    for url in [
        format!("http://{host}/jobs/work-001/input.json"),
        format!("https://user@{host}/jobs/work-001/input.json"),
        format!("https://:@{host}/jobs/work-001/input.json"),
        format!("https://{host}:8443/jobs/work-001/input.json"),
        format!("https://{host}/jobs/work-001/input.json#part"),
        format!("https://{host}/jobs/other/../work-001/input.json"),
        format!("https://{host}/jobs%2Fwork-001/input.json"),
        format!("https://{host}/jobs/other/input.json"),
        "/jobs/work-001/input.json".to_owned(),
    ] {
        let mut changed = start.clone();
        changed.input.url = url.clone();
        assert_eq!(refusal(validate_grants(&changed, &accepting(&[S3]))), Some(Code::InvalidInput), "{url}");
    }
    for url in [format!("{S3}/?acl"), format!("{S3}/jobs/"), format!("{S3}/#part")] {
        let mut changed = start.clone();
        changed.output.url = url.clone();
        assert_eq!(refusal(validate_grants(&changed, &accepting(&[S3]))), Some(Code::InvalidInput), "{url}");
    }
    // The default port and the root without its slash name the same objects.
    let mut same = start.clone();
    same.input.url = format!("https://{host}:443/jobs/work-001/input.json");
    same.output.url = S3.to_owned();
    validate_grants(&same, &accepting(&[S3])).unwrap();
}

#[tokio::test]
async fn a_field_that_changes_where_or_how_the_output_is_kept_is_refused() {
    let start = s3_start().await;
    for (name, value) in [
        ("acl", "private"),
        ("Content-Type", "application/json"),
        ("success_action_status", "204"),
        ("bucket", "milo-private"),
        ("x-amz-meta-anything", "value"),
    ] {
        validate_grants(&with_field(&start, name, value), &accepting(&[S3])).unwrap();
    }
    for (name, value) in [
        ("acl", "public-read"),
        ("Content-Type", "text/html"),
        ("success_action_status", "200"),
        ("bucket", "another"),
        ("key", "jobs/other/output.json"),
        ("KEY", "jobs/work-001/output.json"),
        ("success_action_redirect", "https://attacker.example"),
        ("Policy", ""),
        ("Policy", "bm90IGpzb24="),
    ] {
        let refused = validate_grants(&with_field(&start, name, value), &accepting(&[S3]));
        assert_eq!(refusal(refused), Some(Code::InvalidInput), "{name}: {value}");
    }
    let mut many = start.clone();
    for index in 0..28 {
        many.output.fields.set(format!("x-amz-meta-{index}"), String::new());
    }
    validate_grants(&many, &accepting(&[S3])).unwrap();
    many.output.fields.set("x-amz-meta-28", String::new());
    assert_eq!(refusal(validate_grants(&many, &accepting(&[S3]))), Some(Code::InvalidInput));
}

#[tokio::test]
async fn a_policy_must_fix_the_key_and_the_bucket_and_bound_the_length() {
    let start = s3_start().await;
    let expires_at = start.output.expires_at;
    let most = start.output.max_bytes;
    let accepts = |expires_at: i64, conditions: Vec<Value>| {
        let policy = policy(expires_at, conditions);
        refusal(validate_grants(&with_field(&start, "Policy", &policy), &accepting(&[S3])))
    };
    let complete = s3_conditions(&start);
    assert_eq!(accepts(expires_at, complete.clone()), None);
    let written_out = vec![
        arr!["eq", "$bucket", "milo-private"],
        arr!["eq", "$key", "jobs/work-001/output.json"],
        arr!["content-length-range", 1, most],
    ];
    assert_eq!(accepts(expires_at, written_out), None);
    for missing in 0..complete.len() {
        let mut conditions = complete.clone();
        conditions.remove(missing);
        assert_eq!(accepts(expires_at, conditions), Some(Code::InvalidInput), "without condition {missing}");
    }
    for (index, looser) in [
        (1, arr!["starts-with", "$key", "jobs/work-001/output.json"]),
        (1, one("key", "jobs/other/output.json")),
        (0, one("bucket", "another")),
        (2, arr!["content-length-range", 0, most + 1]),
        (2, arr!["content-length-range", -1, most]),
        (2, arr!["content-length-range", 5, 4]),
        (2, arr!["content-length-range", "0", "10"]),
        (2, arr!["content-length-range", 0, 10, 20]),
    ] {
        let mut conditions = complete.clone();
        conditions[index] = looser.clone();
        assert_eq!(accepts(expires_at, conditions), Some(Code::InvalidInput), "{looser:?}");
    }
    // A policy expires with its grant at the latest, and has not expired.
    assert_eq!(accepts(expires_at + 1, complete.clone()), Some(Code::InvalidInput));
    assert_eq!(accepts(system_now() - 1, complete), Some(Code::InvalidInput));
}

/// The fields and conditions of the S3 SDK's signature.
#[test]
fn the_grants_the_s3_sdk_signs_for_a_job_are_accepted() {
    let origin = "https://milo-fixture.s3.ap-northeast-2.amazonaws.com";
    let signed = system_now() / 1000 * 1000;
    let expires_at = signed + 9 * HOUR;
    let key = "jobs/expiry-test/output.json";
    let written: String = js::iso_string(signed as f64).replace(['-', ':'], "");
    let date = format!("{}Z", &written[..15]);
    let credential = format!("test-only/{}/ap-northeast-2/s3/aws4_request", &date[..8]);
    let fields = [
        ("Content-Type", "application/json"),
        ("bucket", "milo-fixture"),
        ("X-Amz-Algorithm", "AWS4-HMAC-SHA256"),
        ("X-Amz-Credential", &credential),
        ("X-Amz-Date", &date),
        ("key", key),
    ];
    let most = 64 * 1024 * 1024;
    let mut conditions: Vec<Value> =
        vec![arr!["content-length-range", 1, most], arr!["eq", "$Content-Type", "application/json"]];
    conditions.extend(fields.iter().map(|(name, value)| one(name, value)));
    let mut start = RuntimeStart::new(cruntime::RuntimeStartOperation::Start);
    start.version = 1;
    start.work_id = "expiry-test".to_owned();
    start.expected_revision = REVISION.to_owned();
    start.input = cruntime::RuntimeStartInput {
        url: format!(
            "{origin}/jobs/expiry-test/input.json?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Date={date}\
             &X-Amz-Expires=32400&X-Amz-Signature=fixture&versionId=fixed-input-version"
        ),
        sha256: digest("input"),
        bytes: 5,
        expires_at,
    };
    start.output = cruntime::RuntimeStartOutput {
        url: format!("{origin}/"),
        fields: fields.into_iter().map(|(name, value)| (name, value.to_owned())).collect(),
        expires_at,
        max_bytes: most,
    };
    start.output.fields.set("Policy", policy(expires_at, conditions));
    start.output.fields.set("X-Amz-Signature", "0".repeat(64));
    validate_grants(&start, &accepting(&[origin])).unwrap();
}

/// The recording is a start with grants that the control service signed for a job, its output two seconds after its
/// input: the policy expires with the output grant, later than the input grant.
#[test]
fn the_grants_the_control_service_signs_hold_until_the_input_grant_expires() {
    let start: RuntimeStart = cruntime::decode(include_bytes!("../../testdata/api-signed-start.json")).unwrap();
    assert!(start.input.expires_at < start.output.expires_at);
    let options = accepting(&["https://milo-fixture.s3.ap-northeast-2.amazonaws.com"]);
    let signed = start.input.expires_at - 9 * HOUR;
    validate_grants(&start, &at(signed, &options)).unwrap();
    validate_grants(&start, &at(start.input.expires_at - 1, &options)).unwrap();
    let refused = validate_grants(&start, &at(start.input.expires_at, &options));
    assert_eq!(refusal(refused), Some(Code::InvalidInput));
}

#[tokio::test]
async fn the_development_store_is_only_the_explicit_origin_bucket_and_job_paths() {
    let store = Store::with(Some("milo-private"), false).await;
    let development = |origin: &str, bucket: &str| Options {
        development_object_store: Some(DevelopmentObjectStore {
            origin: origin.to_owned(),
            bucket: bucket.to_owned(),
        }),
        ..Options::default()
    };
    let origin = store.server.url();
    validate_grants(&store.start, &development(origin, "milo-private")).unwrap();
    for options in [
        Options::default(),
        development("http://other-objects:9000", "milo-private"),
        development(origin, "another"),
        development(origin, "Not_a_bucket"),
        development(&format!("{origin}/"), "milo-private"),
        development(&origin.replace("http:", "https:"), "milo-private"),
        development("objects", "milo-private"),
    ] {
        assert_eq!(refusal(validate_grants(&store.start, &options)), Some(Code::InvalidInput));
    }
    let mut other = store.start.clone();
    other.input.url = format!("{origin}/other/jobs/work-001/input.json");
    let refused = validate_grants(&other, &development(origin, "milo-private"));
    assert_eq!(refusal(refused), Some(Code::InvalidInput));
    // Its policy fixes the bucket, although a loopback test's need not.
    let conditions = vec![one("key", "jobs/work-001/output.json"), arr!["content-length-range", 0, 10]];
    let policy = policy(store.start.output.expires_at, conditions);
    let anywhere = with_field(&store.start, "Policy", &policy);
    assert_eq!(refusal(validate_grants(&anywhere, &store.grants)), Some(Code::InvalidInput));
}

#[test]
fn a_policy_that_is_no_document_is_refused() {
    let start: RuntimeStart = cruntime::decode(include_bytes!("../../testdata/api-signed-start.json")).unwrap();
    let signed = start.input.expires_at - 9 * HOUR;
    let options = at(signed, &accepting(&["https://milo-fixture.s3.ap-northeast-2.amazonaws.com"]));
    let conditions = arr![one("key", "jobs/expiry-test/output.json")];
    for document in [
        Value::Null.to_json(),
        arr![].to_json(),
        Object::new().with("conditions", conditions.clone()).to_json(),
        Object::new().with("expiration", 1).with("conditions", conditions.clone()).to_json(),
        Object::new().with("expiration", "soon").with("conditions", conditions.clone()).to_json(),
        Object::new().with("expiration", js::iso_string(signed as f64 + 1000.0)).to_json(),
    ] {
        let policy = base64::prelude::BASE64_STANDARD.encode(&document);
        let refused = validate_grants(&with_field(&start, "Policy", &policy), &options);
        assert_eq!(refusal(refused), Some(Code::InvalidInput), "{document}");
    }
}
