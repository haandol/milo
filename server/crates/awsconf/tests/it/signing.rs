use awsconf::{Credentials, canonical_query, sign};
use bytes::Bytes;

const AT: i64 = 1_795_395_723_000;

fn example(token: Option<&str>) -> Credentials {
    let secret = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";
    Credentials::new("AKIDEXAMPLE", secret, token.map(str::to_owned), None, "test")
}

fn request(method: &str, url: &str, body: &'static str) -> http::Request<Bytes> {
    http::Request::builder().method(method).uri(url).body(Bytes::from(body)).unwrap()
}

fn header<'a>(request: &'a http::Request<Bytes>, name: &str) -> &'a str {
    request.headers().get(name).map_or("", |value| value.to_str().unwrap())
}

#[test]
fn signs_the_published_example() {
    let mut vanilla = request("GET", "https://example.amazonaws.com/", "");
    sign(&mut vanilla, &example(None), "us-east-1", "service", 1_440_938_160_000).unwrap();
    assert_eq!(
        header(&vanilla, "authorization"),
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20150830/us-east-1/service/aws4_request, \
         SignedHeaders=host;x-amz-date, \
         Signature=5fa00fa31553b73ebf1942676e86291e8372ff2a2260956d9b8aae1d763fbf31"
    );
}

#[test]
fn signs_the_query_and_the_session_token() {
    let query = canonical_query([("time", "1700000000"), ("query", "sum({\"milo.factory.in_flight\"}) or 0*x")]);
    // Spaces are %20, never '+'.
    assert_eq!(query, "query=sum%28%7B%22milo.factory.in_flight%22%7D%29%20or%200%2Ax&time=1700000000");
    let url = format!("https://monitoring.ap-northeast-2.amazonaws.com/api/v1/query?{query}");
    let mut asked = request("GET", &url, "");
    sign(&mut asked, &example(Some("session-token")), "ap-northeast-2", "monitoring", AT).unwrap();
    assert_eq!(asked.headers().len(), 3);
    assert_eq!(header(&asked, "x-amz-date"), "20261123T010203Z");
    assert_eq!(header(&asked, "x-amz-security-token"), "session-token");
    assert_eq!(
        header(&asked, "authorization"),
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261123/ap-northeast-2/monitoring/aws4_request, \
         SignedHeaders=host;x-amz-date;x-amz-security-token, \
         Signature=fe1012fa59bceb880c5738b6a72a4b9bf9692b35f074e6b3c6c73098a838bd86"
    );
    assert_eq!(asked.uri(), url.as_str());
}

#[test]
fn signs_the_hash_of_a_body() {
    let url = "https://monitoring.ap-northeast-2.amazonaws.com/v1/metrics";
    let mut posted = request("POST", url, "{\"resourceMetrics\":[]}");
    posted.headers_mut().insert("content-type", "application/json".parse().unwrap());
    sign(&mut posted, &example(Some("session-token")), "ap-northeast-2", "monitoring", AT).unwrap();
    assert_eq!(
        header(&posted, "x-amz-content-sha256"),
        "9f798c168d6b36b4347eb64c5bc9dc316ff1811ce866529d7d1d4d3fe82a9df5"
    );
    assert_eq!(
        header(&posted, "authorization"),
        "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20261123/ap-northeast-2/monitoring/aws4_request, \
         SignedHeaders=content-type;host;x-amz-content-sha256;x-amz-date;x-amz-security-token, \
         Signature=ae9d3b2620e62362a9b4185411475d07c7698f0a2dfc97990f2b9428983eb0f0"
    );
}
