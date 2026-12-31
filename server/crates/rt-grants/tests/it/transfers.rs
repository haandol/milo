use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use cruntime::{
    Kind, ModelCall, ModelCallEarlier, ModelMessage, ModelMessageRole, RuntimeError, RuntimeObservationUpload,
    RuntimeOutput,
};
use ctx::Ctx;
use domain::Code;
use http::{Request, Response};
use httpc::Body;
use httpc::testing::Server;
use jsjson::Object;
use rt_grants::{Options, download_input, upload_output};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::{REVISION, Store, digest, payload, policy, refusal};

fn output() -> RuntimeOutput {
    RuntimeOutput {
        version: 1,
        work_id: "work-001".to_owned(),
        input_digest: digest("input"),
        revision: REVISION.to_owned(),
        active_ms: 10,
        terminated: true,
        error: Some(RuntimeError::Cancelled),
        ..RuntimeOutput::default()
    }
}

#[tokio::test]
async fn the_length_and_the_digest_are_checked_before_an_input_can_become_work() {
    let store = Store::start().await;
    let ctx = Ctx::background();
    let download = || download_input(&ctx, &store.start, &store.grants);
    store.set_object(Object::new().with("kind", "check").with("note", "another input").to_json());
    assert_eq!(refusal(download().await), Some(Code::InvalidInput));
    // The same length with other bytes fails the digest.
    store.set_object(" ".repeat(payload().len()));
    assert_eq!(refusal(download().await), Some(Code::InvalidInput));
    store.set_object(payload());
    let input = download().await.unwrap();
    assert_eq!((input.kind, input.checks.unwrap().len()), (Kind::Check, 1));
}

#[tokio::test]
async fn an_object_with_the_right_digest_is_still_no_input_unless_the_contract_takes_it() {
    let mut store = Store::start().await;
    let marked = format!("\u{FEFF}{}", payload()).into_bytes();
    for (object, want) in [
        (marked, None),
        (b"{\"kind\":\"check\"}".to_vec(), Some(Code::InvalidInput)),
        (b"\"\xFF\"".to_vec(), Some(Code::InvalidInput)),
    ] {
        store.start.input.bytes = object.len() as i64;
        store.start.input.sha256 = digest(&object);
        store.set_object(object);
        assert_eq!(refusal(download_input(&Ctx::background(), &store.start, &store.grants).await), want);
    }
}

#[tokio::test]
async fn a_granted_url_with_a_raw_space_in_its_query_is_never_sent() {
    let mut store = Store::start().await;
    store.start.input.url.push_str("?name=an input");
    let download = download_input(&Ctx::background(), &store.start, &store.grants).await;
    assert_eq!((refusal(download), store.reads()), (Some(Code::ProviderUnavailable), 0));
}

#[tokio::test]
async fn nothing_is_read_under_grants_that_are_refused() {
    let store = Store::start().await;
    let mut sibling = store.start.clone();
    sibling.input.url = format!("{}/jobs/other/input.json", store.server.url());
    let mut public = store.start.clone();
    public.output.fields.set("acl", "public-read".to_owned());
    let mut other_key = store.start.clone();
    other_key.output.fields.set("key", "jobs/other/output.json".to_owned());
    let mut unconstrained = store.start.clone();
    unconstrained.output.fields.set("Policy", policy(store.start.output.expires_at, vec![]));
    for start in [sibling, public, other_key, unconstrained] {
        let refused = download_input(&Ctx::background(), &start, &store.grants).await;
        assert_eq!(refusal(refused), Some(Code::InvalidInput));
    }
    // Loopback without the allowance.
    let refused = download_input(&Ctx::background(), &store.start, &Options::default()).await;
    assert_eq!(refusal(refused), Some(Code::InvalidInput));
    assert_eq!(store.reads(), 0);
}

#[tokio::test]
async fn a_redirect_of_the_input_is_never_followed() {
    let store = Store::start().await;
    let target = store.start.input.url.clone();
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let redirecting = Server::start(move |_: Request<Bytes>| {
        count.fetch_add(1, Ordering::SeqCst);
        let answer = Response::builder().status(302).header("location", &target).body(Body::empty()).unwrap();
        async move { Ok(answer) }
    })
    .await;
    let mut start = store.start.clone();
    start.input.url = format!("{}/jobs/work-001/input.json", redirecting.url());
    let refused = download_input(&Ctx::background(), &start, &store.grants).await;
    assert_eq!(refusal(refused), Some(Code::ProviderUnavailable));
    assert_eq!((asked.load(Ordering::SeqCst), store.reads()), (1, 0));
}

#[tokio::test]
async fn an_encoded_a_refused_and_a_missing_answer_are_unavailable() {
    let store = Store::start().await;
    for answer in [Some((200, "gzip")), Some((403, "")), None] {
        let server = Server::start(move |_: Request<Bytes>| async move {
            let (status, encoding) = answer.ok_or_else(|| httpc::Error::unanswered(base::err!("closed")))?;
            let answer = Response::builder().status(status);
            let answer = if encoding.is_empty() { answer } else { answer.header("content-encoding", encoding) };
            Ok(answer.body(Body::from(payload())).unwrap())
        })
        .await;
        let mut start = store.start.clone();
        start.input.url = format!("{}/jobs/work-001/input.json", server.url());
        let refused = download_input(&Ctx::background(), &start, &store.grants).await;
        assert_eq!(refusal(refused), Some(Code::ProviderUnavailable), "{answer:?}");
    }
}

#[tokio::test]
async fn the_output_is_uploaded_for_its_job_with_the_grants_fields_in_order() {
    let mut store = Store::start().await;
    let fields = &mut store.start.output.fields;
    fields.set("x-amz-meta-\"note\"", "two\r\nlines".to_owned());
    let upload = upload_output(&Ctx::background(), &store.start, &output(), &store.grants).await.unwrap();
    let uploads = store.state.uploads.lock().unwrap();
    let [received] = uploads.as_slice() else { panic!("{} uploads", uploads.len()) };
    let sent: RuntimeOutput = cruntime::decode(&received.file).unwrap();
    assert_eq!(sent, output());
    let confirmed = RuntimeObservationUpload {
        confirmed: true,
        sha256: digest(&received.file),
        bytes: received.file.len() as i64,
    };
    assert_eq!(upload, confirmed);
    let granted: Vec<(String, String)> =
        store.start.output.fields.iter().map(|(name, value)| (name.replace('"', "\\\""), value.clone())).collect();
    assert_eq!(received.fields, granted);
}

#[tokio::test]
async fn an_ambiguous_upload_is_neither_sent_again_nor_confirmed() {
    let store = Store::with(None, true).await;
    let ambiguous = upload_output(&Ctx::background(), &store.start, &output(), &store.grants).await;
    assert_eq!(refusal(ambiguous), Some(Code::OutcomeUnknown));
    assert_eq!(store.uploads(), 1);
}

/// A store that answers one request on each connection, promises to keep it and closes it without an answer as soon as
/// anything more arrives on it, as one does whose time for idle connections ends just then. It answers a download with
/// the job's input.
async fn store_that_closes_kept_connections() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut connection, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = Vec::new();
                while !is_whole(&request) {
                    assert_ne!(connection.read_buf(&mut request).await.unwrap(), 0);
                }
                let body = if request.starts_with(b"GET ") { payload() } else { String::new() };
                let head = "HTTP/1.1 200 OK\r\nConnection: keep-alive\r\nContent-Length";
                connection.write_all(format!("{head}: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                let _ = connection.read_u8().await;
            });
        }
    });
    url
}

/// Whether the request's head and as much of its body as the head states have arrived.
fn is_whole(request: &[u8]) -> bool {
    let Some(end) = request.windows(4).position(|text| text == b"\r\n\r\n") else { return false };
    let head = String::from_utf8_lossy(&request[..end]).to_lowercase();
    let length = head.lines().find_map(|line| line.strip_prefix("content-length:"));
    request.len() >= end + 4 + length.map_or(0, |length| length.trim().parse().unwrap())
}

/// An upload is never sent again, so it must not be lost on a connection an earlier transfer left open.
#[tokio::test]
async fn an_upload_does_not_depend_on_a_connection_the_store_may_have_closed() {
    let store = Store::start().await;
    let url = store_that_closes_kept_connections().await;
    let mut start = store.start.clone();
    start.input.url = format!("{url}/jobs/work-001/input.json");
    start.output.url = format!("{url}/");
    for _ in 0..2 {
        download_input(&Ctx::background(), &start, &store.grants).await.unwrap();
        let upload = upload_output(&Ctx::background(), &start, &output(), &store.grants).await;
        assert!(upload.unwrap().confirmed);
    }
}

#[tokio::test]
async fn the_development_store_serves_both_transfers() {
    let store = Store::with(Some("milo-private"), false).await;
    let grants = Options { allow_local_test_urls: false, ..store.grants.clone() };
    download_input(&Ctx::background(), &store.start, &grants).await.unwrap();
    let upload = upload_output(&Ctx::background(), &store.start, &output(), &grants).await.unwrap();
    assert!(upload.confirmed);
    assert_eq!((store.reads(), store.uploads()), (1, 1));
}

#[tokio::test]
async fn an_expired_grant_and_an_output_past_its_limit_upload_nothing() {
    let store = Store::start().await;
    let expires_at = store.start.output.expires_at;
    let late = Options { now: Arc::new(move || expires_at), ..store.grants.clone() };
    let expired = upload_output(&Ctx::background(), &store.start, &output(), &late).await;
    assert_eq!(refusal(expired), Some(Code::OutcomeUnknown));
    let mut small = store.start.clone();
    small.output.max_bytes = 10;
    let too_large = upload_output(&Ctx::background(), &small, &output(), &store.grants).await;
    assert_eq!(refusal(too_large), Some(Code::InvalidInput));
    assert_eq!(store.uploads(), 0);
}

#[tokio::test]
async fn an_output_that_breaks_the_contract_uploads_nothing() {
    let store = Store::start().await;
    let call = ModelCall { model: "fixture".to_owned(), ..ModelCall::default() };
    let marked = ModelCall {
        messages_omitted: Some(true),
        input: vec![ModelMessage::new(ModelMessageRole::User)],
        ..call.clone()
    };
    let ahead = ModelCall { earlier: Some(ModelCallEarlier { call: 1, messages: 1 }), ..call.clone() };
    for broken in [
        RuntimeOutput { error: None, ..output() },
        RuntimeOutput { revision: "main".to_owned(), ..output() },
        RuntimeOutput { model_calls: Some(vec![marked]), ..output() },
        RuntimeOutput { model_calls: Some(vec![call, ahead]), ..output() },
    ] {
        let refused = upload_output(&Ctx::background(), &store.start, &broken, &store.grants).await;
        assert_eq!(refusal(refused), Some(Code::InvalidInput));
    }
    assert_eq!(store.uploads(), 0);
}

#[tokio::test]
async fn a_transfer_ends_when_its_grant_expires() {
    let mut store = Store::start().await;
    // The transfer has a millisecond left when the request is made.
    let now = store.start.output.expires_at - 1;
    store.grants.now = Arc::new(move || now);
    let silent = Server::start(|_: Request<Bytes>| std::future::pending()).await;
    store.start.output.url = format!("{}/", silent.url());
    let unanswered = upload_output(&Ctx::background(), &store.start, &output(), &store.grants).await;
    assert_eq!(refusal(unanswered), Some(Code::OutcomeUnknown));
}
