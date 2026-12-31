use std::sync::{Arc, Mutex};

use bytes::Bytes;
use ctx::Ctx;
use domain::Code;
use futures::stream;
use http::{Method, Request, Response, StatusCode};
use http_body::Frame;
use http_body_util::StreamBody;
use httpc::Body;
use jsjson::obj;
use store::{BodyBlob, CanonicalBlobs};

use artifacts::{Artifacts, Options};

use crate::{Provider, answer, at_version, code, credentials, refused};

#[tokio::test]
async fn a_write_refused_for_what_is_not_there_is_not_read() {
    let provider = Provider::default();
    let artifacts = provider.artifacts(|_, _| refused(403, "AccessDenied"));
    assert!(artifacts.write(&Ctx::background(), Bytes::from_static(b"{}")).await.is_err());
    assert_eq!(provider.count(), 1);
}

#[tokio::test]
async fn a_missing_result_is_told_apart_from_a_denied_one_by_listing_its_key() {
    let ctx = &Ctx::background();
    let provider = Provider::default();
    let listing = Arc::new(Mutex::new(""));
    let artifacts = provider.artifacts({
        let listing = listing.clone();
        move |request, _| {
            if !request.uri().query().unwrap_or_default().contains("list-type=2") {
                return refused(403, "AccessDenied");
            }
            let listed = listing.lock().unwrap();
            let body =
                format!(r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult>{listed}</ListBucketResult>"#);
            answer(200, &[("content-type", "application/xml")], &body)
        }
    });
    assert_eq!(artifacts.result(ctx, "jobs/missing/output.json").await.unwrap(), None);
    let asked = provider.asked();
    assert_eq!(asked.len(), 2);
    let listed = uri::parse(&asked[1].1).unwrap();
    assert!(listed.path().starts_with("/milo-fixture"), "{}", asked[1].1);
    assert_eq!(listed.query().get("prefix"), Some("jobs/missing/output.json"));
    assert_eq!(listed.query().get("max-keys"), Some("1"));

    *listing.lock().unwrap() = "<Contents><Key>jobs/private/output.json</Key></Contents>";
    assert_eq!(code(artifacts.result(ctx, "jobs/private/output.json").await), Some(Code::ProviderDenied));
}

/// Only a listing says that there is no such object; the runtime's output may be there all the same.
#[tokio::test]
async fn an_answer_that_is_no_listing_does_not_show_that_a_result_is_missing() {
    for body in ["", "<html>please sign in</html>"] {
        let artifacts = Provider::default().artifacts(move |request, _| {
            let is_listing = request.uri().query().unwrap_or_default().contains("list-type=2");
            if is_listing { answer(200, &[], body) } else { refused(403, "AccessDenied") }
        });
        let result = artifacts.result(&Ctx::background(), "jobs/job-1/output.json").await;
        assert!(result.is_err(), "{body}");
    }
}

#[tokio::test]
async fn a_result_whose_listing_is_denied_stays_uncertain_and_a_canonical_key_is_no_result() {
    let ctx = &Ctx::background();
    let provider = Provider::default();
    let artifacts = provider.artifacts(|_, _| refused(403, "AccessDenied"));
    assert!(artifacts.result(ctx, "jobs/unverified/output.json").await.is_err());
    assert_eq!(code(artifacts.result(ctx, "canonical/private.json").await), Some(Code::InvalidInput));
    assert_eq!(provider.count(), 2);
}

#[tokio::test]
async fn a_result_is_read_and_a_missing_one_is_none() {
    let checked = r#"{"result":"checked"}"#;
    for (given, expected) in [
        ((|| answer(200, &[], r#"{"result":"checked"}"#)) as fn() -> Response<Body>, Ok(Some(checked))),
        (|| refused(404, "NoSuchKey"), Ok(None)),
        (|| answer(404, &[], ""), Ok(None)),
        (|| answer(404, &[], "<html>no such page"), Err(Code::ProviderUnavailable)),
        (|| refused(500, "InternalError"), Err(Code::ProviderUnavailable)),
        (|| answer(200, &[("content-length", "67108865")], "x"), Err(Code::ProviderUnavailable)),
    ] {
        let artifacts = Provider::default().artifacts(move |_, _| given());
        let result = artifacts.result(&Ctx::background(), "jobs/job-1/output.json").await;
        let result = result.map_err(|error| domain::code_of(&error));
        assert_eq!(result, expected.map(|body| body.map(Bytes::from)));
    }
}

#[tokio::test]
async fn a_canonical_body_that_is_not_what_its_reference_states_is_refused() {
    let digest = "a".repeat(64);
    let key = format!("canonical/{digest}.json");
    let provider = Provider::default();
    let artifacts = provider.artifacts(|_, _| answer(200, &[], "wrong"));
    let reference = BodyBlob { key: key.clone(), sha256: digest.clone(), bytes: 5 };
    assert_eq!(code(artifacts.read(&Ctx::background(), &reference).await), Some(Code::NotReady));
    assert_eq!(provider.count(), 1);
    for reference in [
        BodyBlob { key: "jobs/job-1/output.json".to_owned(), sha256: digest.clone(), bytes: 5 },
        BodyBlob { key, sha256: digest, bytes: 64 * 1024 * 1024 + 1 },
    ] {
        assert_eq!(code(artifacts.read(&Ctx::background(), &reference).await), Some(Code::NotReady));
    }
    assert_eq!(provider.count(), 1);
}

/// An answer whose connection is lost within its body.
fn broken_off() -> Response<Body> {
    let frames = [Ok(Frame::data(Bytes::from_static(b"{\"can"))), Err(base::err!("connection reset"))];
    Response::new(Body::new(StreamBody::new(stream::iter(frames))))
}

#[tokio::test]
async fn a_read_that_a_lost_connection_ends_is_made_once_more() {
    let ctx = &Ctx::background();
    let body = Bytes::from(obj! { "canonical" => true }.to_json());
    for losses in [1, 2] {
        let provider = Provider::default();
        let reference = {
            let writing = Provider::default().artifacts(|_, _| at_version("v1"));
            writing.write(ctx, body.clone()).await.unwrap()
        };
        let whole = body.clone();
        let artifacts = provider.artifacts(move |_, before| {
            if before < losses { broken_off() } else { Response::new(Body::from(whole.clone())) }
        });
        let read = artifacts.read(ctx, &reference).await;
        assert_eq!(read.ok(), (losses == 1).then(|| body.clone()), "{losses} losses");
        assert_eq!(provider.count(), 2, "{losses} losses");
    }
}

#[tokio::test]
async fn a_write_whose_answer_is_lost_is_settled_by_what_is_there() {
    let body = Bytes::from_static(b"{}");
    for (arrived, expected) in [(true, vec!["PUT", "GET"]), (false, vec!["PUT"])] {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let client = awsconf::http_client({
            let (asked, body) = (asked.clone(), body.clone());
            move |request: Request<Bytes>| {
                asked.lock().unwrap().push(request.method().to_string());
                let answer = match (request.method(), arrived) {
                    (&Method::PUT, true) => Err(httpc::Error::unanswered(base::err!("connection reset"))),
                    (&Method::PUT, false) => Err(httpc::Error::unsent(base::err!("connection refused"))),
                    _ => Ok(Response::new(Body::from(body.clone()))),
                };
                async { answer }
            }
        });
        let config = awsconf::with_credentials("us-east-1", credentials(None), client);
        let artifacts = Artifacts::new("milo-fixture", &config, Options::default()).unwrap();
        let written = artifacts.write(&Ctx::background(), body.clone()).await;
        assert_eq!(written.is_ok(), arrived);
        assert_eq!(*asked.lock().unwrap(), expected);
    }
}

#[tokio::test]
async fn a_write_refused_for_what_is_there_is_settled_by_what_is_there() {
    let ctx = &Ctx::background();
    for given in [
        (|| refused(412, "PreconditionFailed")) as fn() -> Response<Body>,
        || refused(409, "ConditionalRequestConflict"),
        // The status alone says it.
        || answer(412, &[], ""),
        || answer(412, &[], "<html>it is there"),
        // The refusal broke off.
        || {
            let mut refusal = broken_off();
            *refusal.status_mut() = StatusCode::PRECONDITION_FAILED;
            refusal
        },
    ] {
        for (there, expected) in [("{}", None), ("[]", Some(Code::Conflict))] {
            let provider = Provider::default();
            let artifacts =
                provider.artifacts(move |_, before| if before == 0 { given() } else { answer(200, &[], there) });
            assert_eq!(code(artifacts.write(ctx, Bytes::from_static(b"{}")).await), expected);
            assert_eq!(provider.count(), 2);
        }
    }
}

#[tokio::test]
async fn the_bucket_is_under_the_path_of_its_endpoint() {
    let ctx = &Ctx::background();
    for endpoint in ["http://127.0.0.1:1/store", "http://127.0.0.1:1/store/"] {
        let provider = Provider::default();
        let config = provider.config("us-east-1", credentials(None), |_, _| at_version("v1"));
        let options = Options { endpoint: Some(endpoint.to_owned()), path_style: true, ..Options::default() };
        let artifacts = Artifacts::new("milo-fixture", &config, options).unwrap();
        let prepared = artifacts.prepare(ctx, "work-1", Bytes::from_static(b"{}")).await.unwrap();
        let bucket = "http://127.0.0.1:1/store/milo-fixture";
        assert_eq!(prepared.output.url, bucket);
        assert!(prepared.input.url.starts_with(&format!("{bucket}/jobs/work-1/input.json?")), "{endpoint}");
        assert!(provider.asked()[0].1.starts_with(&format!("{bucket}/jobs/work-1/input.json")), "{endpoint}");
    }
}

#[tokio::test]
async fn only_a_development_store_of_plain_http_is_initialized() {
    let ctx = &Ctx::background();
    let provider = Provider::default();
    let config = provider.config("us-east-1", credentials(None), |_, _| at_version(""));
    let artifacts = Artifacts::new("milo-fixture", &config, Options::default()).unwrap();
    assert_eq!(code(artifacts.initialize_local(ctx).await), Some(Code::NotReady));
    assert_eq!(provider.count(), 0);

    let artifacts = provider.artifacts(|_, before| match before {
        0 => refused(409, "BucketAlreadyOwnedByYou"),
        _ => answer(200, &[], ""),
    });
    artifacts.initialize_local(ctx).await.unwrap();
    let asked = provider.asked();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0].0, "PUT");
    assert!(uri::parse(&asked[1].1).unwrap().query().get("versioning").is_some(), "{}", asked[1].1);
}
