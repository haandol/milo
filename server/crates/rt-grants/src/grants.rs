//! Which objects a start's grants may name.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock};

use cruntime::RuntimeStart;
use domain::{Code, ensure, fail};
use jsjson::{Object, Value};
use regex::Regex;
use uri::Url;

use crate::urls::{has_credentials, hostname, is_loopback_url, origin, parse_absolute};

/// The most form fields an output grant may carry.
const MAX_FIELDS: usize = 30;

/// The fields of an output grant besides `x-amz-*`, in lower case.
const ALLOWED_FIELDS: [&str; 6] = ["key", "bucket", "policy", "content-type", "acl", "success_action_status"];

/// The runtime contract's job identifier.
static JOB: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$"));

/// A virtual-hosted S3 bucket endpoint.
static S3_HOST: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"^[a-z0-9][a-z0-9.-]*\.s3(?:\.[a-z0-9-]+)?\.amazonaws\.com(?:\.cn)?$"));

/// A bucket name the development object store may use.
static DEVELOPMENT_BUCKET: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$"));

/// The ECMAScript date time string format: a date (a four-digit or signed six-digit year, then an optional month and
/// day), optionally a time of hours and minutes with optional seconds and fraction, and an optional offset.
static ISO_DATE: LazyLock<Regex> = LazyLock::new(|| {
    js::ascii_pattern(concat!(
        r"^(?:[+-][0-9]{6}|[0-9]{4})(?:-[0-9]{2}(?:-[0-9]{2})?)?",
        r"(?:T[0-9]{2}:[0-9]{2}(?::[0-9]{2}(?:\.[0-9]+)?)?(?:Z|[+-][0-9]{2}:[0-9]{2})?)?$",
    ))
});

/// One of a job's two private objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Input,
    Output,
}

/// The object key of a job's input or output, which the caller and the runtime share, so that a grant cannot point at
/// another job's. A job identifier outside the contract's form is `invalid_input`.
pub fn key(job: &str, kind: ObjectKind) -> base::Result<String> {
    ensure(JOB.is_match(job), Code::InvalidInput)?;
    let name = match kind {
        ObjectKind::Input => "input",
        ObjectKind::Output => "output",
    };
    Ok(format!("jobs/{job}/{name}.json"))
}

/// The one object store and path-style bucket that the explicit development assembly accepts in place of S3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevelopmentObjectStore {
    /// Its plain-HTTP origin without a path, such as `http://objects:9000`.
    pub origin: String,
    pub bucket: String,
}

/// Which object URLs a runtime accepts.
#[derive(Clone)]
pub struct Options {
    /// The exact virtual-hosted S3 bucket origins grants may name.
    pub allowed_s3_origins: Vec<String>,
    /// Also accepts plain-HTTP loopback URLs, for tests.
    pub allow_local_test_urls: bool,
    /// Set only by the explicit development assembly.
    pub development_object_store: Option<DevelopmentObjectStore>,
    /// The clock, in milliseconds since the epoch.
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            allowed_s3_origins: Vec::new(),
            allow_local_test_urls: false,
            development_object_store: None,
            now: Arc::new(base::system_now),
        }
    }
}

/// Reads a grant's URL and accepts only an exact allowed virtual-hosted S3 origin over HTTPS on its default port, the
/// development store's origin, or an allowed loopback URL. Credentials in the URL, a fragment or a malformed
/// development store are `invalid_input`.
pub(crate) fn grant_url(text: &str, options: &Options) -> base::Result<Url> {
    let url = parse_absolute(text)
        .filter(|url| !has_credentials(url) && url.fragment().is_empty())
        .ok_or(Code::InvalidInput)?;
    if let Some(store) = &options.development_object_store {
        let stated = parse_absolute(&store.origin).ok_or(Code::InvalidInput)?;
        let is_well_formed = origin(&stated) == store.origin
            && stated.scheme() == "http"
            && DEVELOPMENT_BUCKET.is_match(&store.bucket);
        ensure(is_well_formed, Code::InvalidInput)?;
        if origin(&url) == store.origin {
            return Ok(url);
        }
    }
    if options.allow_local_test_urls && is_loopback_url(&url) {
        return Ok(url);
    }
    let is_allowed = url.scheme() == "https"
        && matches!(url.port(), "" | "443")
        && options.allowed_s3_origins.contains(&origin(&url))
        && S3_HOST.is_match(&hostname(&url));
    ensure(is_allowed, Code::InvalidInput)?;
    Ok(url)
}

/// The URL's path as it is spelled, `/` when it has none.
fn pathname(url: &Url) -> String {
    let path = url.escaped_path();
    if path.is_empty() { "/".to_owned() } else { path.into_owned() }
}

/// Checks a start's object grants before any object is read. The input URL must name exactly the job's input object and
/// the output URL the bucket's root, without a query; neither may have expired. The output's form fields (at most 30,
/// distinct whatever their letters' case) may only be the job's output key, the bucket, the policy, a JSON content type,
/// a private ACL, a 204 success status and the `x-amz-*` fields of the signature. Its policy must expire no later than
/// the grant, fix the key, bound the length within the grant's bytes, and fix the bucket unless the target is an allowed
/// loopback test URL. Anything else is `invalid_input`.
pub fn validate_grants(start: &RuntimeStart, options: &Options) -> base::Result<()> {
    let now = (options.now)();
    let source = grant_url(&start.input.url, options)?;
    let target = grant_url(&start.output.url, options)?;
    let input_key = key(&start.work_id, ObjectKind::Input)?;
    let output_key = key(&start.work_id, ObjectKind::Output)?;
    let host = hostname(&target);
    let (prefix, bucket, targets) = match &options.development_object_store {
        Some(store) => {
            let prefix = format!("/{}", store.bucket);
            (prefix.clone(), store.bucket.as_str(), vec![format!("{prefix}/"), prefix])
        }
        None => (String::new(), host.split(".s3.").next().unwrap_or_default(), vec!["/".to_owned()]),
    };
    let names_the_job = pathname(&source) == format!("{prefix}/{input_key}")
        && targets.contains(&pathname(&target))
        && target.raw_query().is_empty();
    ensure(names_the_job, Code::InvalidInput)?;
    ensure(start.input.expires_at > now && start.output.expires_at > now, Code::InvalidInput)?;

    let policy = Policy::read(policy_field(start, &output_key, bucket)?)?;
    ensure(policy.expires_at > now && policy.expires_at <= start.output.expires_at, Code::InvalidInput)?;
    let is_loopback_test = options.allow_local_test_urls && is_loopback_url(&target);
    let may_leave_bucket = options.development_object_store.is_none() && is_loopback_test;
    let is_bounded = policy.fixes("key", &output_key)
        && policy.bounds_length(start.output.max_bytes as f64)
        && (may_leave_bucket || policy.fixes("bucket", bucket));
    ensure(is_bounded, Code::InvalidInput)
}

/// The policy among the output's form fields, once every field is one that a job's private upload may have.
fn policy_field<'a>(start: &'a RuntimeStart, output_key: &str, bucket: &str) -> base::Result<&'a str> {
    let fields = &start.output.fields;
    let names: HashSet<String> = fields.keys().map(|name| name.to_lowercase()).collect();
    let names_the_output = fields.get("key").is_some_and(|key| key == output_key);
    ensure(fields.len() <= MAX_FIELDS && names.len() == fields.len() && names_the_output, Code::InvalidInput)?;
    let mut policy = "";
    for (name, value) in fields.iter() {
        let name = name.to_lowercase();
        ensure(ALLOWED_FIELDS.contains(&name.as_str()) || name.starts_with("x-amz-"), Code::InvalidInput)?;
        let is_private = match name.as_str() {
            "acl" => value == "private",
            "bucket" => value == bucket,
            "content-type" => value == "application/json",
            "success_action_status" => value == "204",
            _ => true,
        };
        ensure(is_private, Code::InvalidInput)?;
        if name == "policy" {
            policy = value;
        }
    }
    if policy.is_empty() { fail(Code::InvalidInput) } else { Ok(policy) }
}

/// What a signed POST policy allows.
struct Policy {
    expires_at: i64,
    conditions: Vec<Value>,
}

impl Policy {
    fn read(encoded: &str) -> base::Result<Policy> {
        let document = js::decode_base64(encoded);
        let document = jsjson::parse(&*js::valid_utf8(&document)).ok();
        let policy = document.as_ref().and_then(Value::as_object).ok_or(Code::InvalidInput)?;
        let expires_at = policy.string("expiration").and_then(|text| parse_date(text.to_str()?));
        let conditions = policy.array("conditions").ok_or(Code::InvalidInput)?.to_vec();
        Ok(Policy { expires_at: expires_at.ok_or(Code::InvalidInput)?, conditions })
    }

    /// Whether a condition says that the field has exactly this value: `{"<field>": value}` or
    /// `["eq", "$<field>", value]`.
    fn fixes(&self, field: &str, value: &str) -> bool {
        let is_value = |stated: &Value| *stated == Value::from(value);
        self.conditions.iter().any(|condition| match condition {
            Value::Object(members) => is_value(Object::member(members, field)),
            Value::Array(parts) => match parts.as_slice() {
                [operator, name, stated, ..] => {
                    *operator == Value::from("eq") && *name == Value::from(format!("${field}")) && is_value(stated)
                }
                _ => false,
            },
            _ => false,
        })
    }

    /// Whether a condition bounds the length of the upload within `most` bytes.
    fn bounds_length(&self, most: f64) -> bool {
        self.conditions.iter().any(|condition| match condition.as_array() {
            Some([operator, Value::Number(low), Value::Number(high)]) => {
                *operator == Value::from("content-length-range") && *low >= 0.0 && high >= low && *high <= most
            }
            _ => false,
        })
    }
}

/// Reads a policy's expiration in the ECMAScript date time string format and no other: a date alone and a time without an
/// offset are UTC.
pub(crate) fn parse_date(text: &str) -> Option<i64> {
    let millis = if ISO_DATE.is_match(text) { js::date_parse(text) } else { f64::NAN };
    (!millis.is_nan()).then_some(millis as i64)
}
