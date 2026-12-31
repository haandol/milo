//! The signatures of a job's grants: a presigned GET of its input and a presigned POST policy for its output.

use aws_sdk_s3::config::endpoint::{DefaultResolver, Params, ResolveEndpoint};
use aws_sigv4::http_request::{
    PercentEncodingMode, SignableBody, SignableRequest, SignatureLocation, SigningSettings,
    UriPathNormalizationMode,
};
use aws_sigv4::sign::v4;
use awsconf::{
    Credentials, ProvideCredentials, SdkConfig, SharedCredentialsProvider, canonical_query, signing_time,
};
use base::{Error, Result, err};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use cruntime::{Record, RuntimeStartOutput};
use ctx::Ctx;
use jsjson::{Value, arr, obj};

use crate::GRANT_LIFETIME;

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const SERVICE: &str = "s3";
const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

/// What the grants of a bucket's objects are signed with, for the address the runtime reaches the bucket at.
pub(crate) struct Grantor {
    bucket: String,
    region: String,
    address: Params,
    credentials: SharedCredentialsProvider,
}

impl Grantor {
    /// Signs grants for the bucket at `endpoint`, AWS S3 in the configuration's Region without one.
    pub(crate) fn new(
        bucket: &str,
        config: &SdkConfig,
        endpoint: Option<&str>,
        path_style: bool,
    ) -> Result<Grantor> {
        let region = config.region().map(ToString::to_string).unwrap_or_default();
        let address = Params::builder()
            .bucket(bucket)
            .region(&region)
            .set_endpoint(endpoint.or(config.endpoint_url()).map(str::to_owned))
            .force_path_style(path_style)
            .use_fips(config.use_fips().unwrap_or_default())
            .use_dual_stack(config.use_dual_stack().unwrap_or_default())
            .build()?;
        let credentials =
            config.credentials_provider().ok_or_else(|| err!("no credentials to sign grants with"))?;
        Ok(Grantor { bucket: bucket.to_owned(), region, address, credentials: awsconf::kept(credentials) })
    }

    /// What the grants of one job are signed with.
    pub(crate) async fn signer(&self, ctx: &Ctx) -> Result<Signer<'_>> {
        let endpoint = DefaultResolver::new()
            .resolve_endpoint(&self.address)
            .await
            .map_err(|error| Error::msg(error.to_string()))?;
        Ok(Signer {
            bucket: &self.bucket,
            region: &self.region,
            address: endpoint.url().trim_end_matches('/').to_owned(),
            credentials: ctx.run(self.credentials.provide_credentials()).await??,
        })
    }
}

/// Signs the grants of one job. Times are milliseconds since the epoch.
pub(crate) struct Signer<'a> {
    bucket: &'a str,
    region: &'a str,
    /// The URL of the bucket, without a slash at its end.
    address: String,
    credentials: Credentials,
}

impl Signer<'_> {
    /// The URL that reads one version of an object until [`GRANT_LIFETIME`] after the second of `at`. The response
    /// carries the object's checksum. The query lists what is signed in sorted order.
    pub(crate) fn read(&self, key: &str, version: &str, at: i64) -> Result<String> {
        let object = format!("{}/{key}", self.address);
        let asked = [
            ("X-Amz-Content-Sha256", UNSIGNED_PAYLOAD),
            ("versionId", version),
            ("x-amz-checksum-mode", "ENABLED"),
            ("x-id", "GetObject"),
        ];
        let identity = self.credentials.clone().into();
        let mut settings = SigningSettings::default();
        settings.signature_location = SignatureLocation::QueryParams;
        settings.expires_in = Some(GRANT_LIFETIME);
        // The bucket reads a path as it is sent.
        settings.percent_encoding_mode = PercentEncodingMode::Single;
        settings.uri_path_normalization_mode = UriPathNormalizationMode::Disabled;
        let params = v4::SigningParams::builder()
            .identity(&identity)
            .region(self.region)
            .name(SERVICE)
            .time(signing_time(at))
            .settings(settings)
            .build()?
            .into();
        let request = SignableRequest::new(
            "GET",
            format!("{object}?{}", canonical_query(asked)),
            std::iter::empty(),
            SignableBody::UnsignedPayload,
        )?;
        let (signature, _) = aws_sigv4::http_request::sign(request, &params)?.into_parts();
        let signed = signature.params().iter().map(|(name, value)| (*name, value.as_ref()));
        Ok(format!("{object}?{}", canonical_query(asked.into_iter().chain(signed))))
    }

    /// The form that uploads an object of 1 to `max_bytes` bytes of JSON until [`GRANT_LIFETIME`] after the second of
    /// `at`: a policy that bounds the length and fixes the content type, every form field, the bucket and the key, and
    /// its signature. The fields are in the order the form sends them.
    pub(crate) fn upload(&self, key: &str, max_bytes: usize, at: i64) -> RuntimeStartOutput {
        let expires_at = expiry(at);
        let date = second(at).replace(['-', ':'], "");
        let day = date.split('T').next().unwrap_or_default();
        let credential =
            format!("{}/{day}/{}/{SERVICE}/aws4_request", self.credentials.access_key_id(), self.region);
        let mut fields: Record<String> = [
            ("Content-Type", "application/json".to_owned()),
            ("bucket", self.bucket.to_owned()),
            ("X-Amz-Algorithm", ALGORITHM.to_owned()),
            ("X-Amz-Credential", credential),
            ("X-Amz-Date", date.clone()),
        ]
        .into();
        if let Some(token) = self.credentials.session_token() {
            fields.set("X-Amz-Security-Token", token.to_owned());
        }
        fields.set("key", key.to_owned());

        let mut conditions =
            vec![arr!["content-length-range", 1, max_bytes], arr!["eq", "$Content-Type", "application/json"]];
        conditions.extend(fields.iter().map(|(name, value)| Value::from(obj! { name.as_str() => value.as_str() })));
        let policy = obj! { "expiration" => second(expires_at), "conditions" => conditions };
        let policy = STANDARD.encode(policy.to_json());
        let secret = self.credentials.secret_access_key();
        let signing_key = v4::generate_signing_key(secret, signing_time(at), self.region, SERVICE);
        let signature = v4::calculate_signature(signing_key, policy.as_bytes());
        fields.set("Policy", policy);
        fields.set("X-Amz-Signature", signature);

        // The root of a bucket that is a host is a path of its own.
        let is_host = self.address.split("://").nth(1).is_some_and(|rest| !rest.contains('/'));
        let url = if is_host { format!("{}/", self.address) } else { self.address.clone() };
        RuntimeStartOutput { url, fields, expires_at, max_bytes: max_bytes as i64 }
    }
}

/// When a grant signed at `at` expires. A signature is dated to the second.
pub(crate) fn expiry(at: i64) -> i64 {
    at - at.rem_euclid(1000) + GRANT_LIFETIME.as_millis() as i64
}

/// The second of `at`, such as `2026-12-05T21:02:36Z`.
fn second(at: i64) -> String {
    js::iso_string((at - at.rem_euclid(1000)) as f64).replace(".000Z", "Z")
}
