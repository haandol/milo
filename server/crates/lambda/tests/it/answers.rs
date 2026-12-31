use bytes::Bytes;
use ctx::Ctx;
use http::{Request, Response};
use lambda::{Answer, Failure};
use tokio::time::Instant;

use crate::runtime_api::{TIME, invoked};

/// A function that does what its event says.
#[tokio::test]
#[ignore = "run by the other tests as a Lambda function"]
async fn function() {
    let failure = lambda::run(async |ctx: &Ctx, event: &[u8]| {
        let event = std::str::from_utf8(event).unwrap();
        match event {
            r#""fail""# => Err(Failure::new("ControlStepFailure", "provider_unavailable")),
            r#""panic""# => panic!("a detail"),
            r#""no JSON""# => Ok(Answer::Json("{".into())),
            r#""no text""# => {
                let header = http::HeaderValue::from_bytes(&[0xff]).unwrap();
                Ok(Answer::Http(Response::builder().header("location", header).body(Bytes::new()).unwrap()))
            }
            r#""wait""# => {
                assert!(ctx.deadline().unwrap() <= Instant::now() + TIME);
                ctx.done().await;
                Ok(Answer::Json(format!("{:?}", ctx.ended().unwrap().to_string())))
            }
            r#""redirect""# => {
                let answer = Response::builder()
                    .status(302)
                    .header("location", "/api/auth/callback")
                    .header("set-cookie", "one=1; HttpOnly; Secure")
                    .header("content-type", "text/plain")
                    .header("set-cookie", "two=2; HttpOnly; Secure");
                Ok(Answer::Http(answer.body(Bytes::from_static(b"redirect")).unwrap()))
            }
            r#""bytes""# => {
                let answer = Response::builder().header("content-type", "application/octet-stream");
                Ok(Answer::Http(answer.body(Bytes::from_static(&[0, 255, 13, 10, 128])).unwrap()))
            }
            r#""nothing""# => {
                let answer = Response::builder().status(204).header("content-type", "text/plain");
                Ok(Answer::Http(answer.body(Bytes::new()).unwrap()))
            }
            r#""large""# => {
                let answer = Response::builder().header("content-type", "text/plain");
                Ok(Answer::Http(answer.body(Bytes::from("한".repeat(3 * 1024 * 1024))).unwrap()))
            }
            _ => Ok(Answer::Json(event.to_owned())),
        }
    })
    .await
    .unwrap_err();
    println!("\nended: {failure}");
}

/// What the function told the Runtime API about each event.
async fn told(events: &[&str]) -> Vec<Request<Bytes>> {
    let (told, printed) = invoked("answers::function", events).await;
    assert!(printed.contains("\nended: "), "{printed}");
    assert_eq!(told.len(), events.len(), "{printed}");
    told
}

fn body(request: &Request<Bytes>) -> &str {
    std::str::from_utf8(request.body()).unwrap()
}

#[tokio::test]
async fn a_value_is_answered_as_the_text_it_was_written_as() {
    let event = r#"{ "text": "\ud800 <&>\u2028", "number": 1.50, "list":[1 , 2] }"#;
    let told = told(&[event, "null"]).await;
    assert_eq!(told[0].uri().path(), "/2018-06-01/runtime/invocation/id-0/response");
    assert_eq!(body(&told[0]), event);
    assert_eq!(told[1].uri().path(), "/2018-06-01/runtime/invocation/id-1/response");
    assert_eq!(body(&told[1]), "null");
}

#[tokio::test]
async fn a_failure_states_its_kind_and_message_and_the_function_goes_on() {
    let told = told(&[r#""fail""#, r#""no JSON""#, r#""no text""#, "1"]).await;
    assert_eq!(told[0].uri().path(), "/2018-06-01/runtime/invocation/id-0/error");
    assert_eq!(body(&told[0]), r#"{"errorType":"ControlStepFailure","errorMessage":"provider_unavailable"}"#);
    assert_eq!(told[1].uri().path(), "/2018-06-01/runtime/invocation/id-1/error");
    assert_eq!(body(&told[1]), r#"{"errorType":"InvalidAnswer","errorMessage":"the answer is no JSON"}"#);
    let no_text = r#"{"errorType":"InvalidAnswer","errorMessage":"a header of the answer is no text"}"#;
    assert_eq!(body(&told[2]), no_text);
    assert_eq!(body(&told[3]), "1");
}

#[tokio::test]
async fn a_panic_fails_only_its_invocation_and_states_no_detail() {
    let told = told(&[r#""panic""#, "1"]).await;
    assert_eq!(told[0].uri().path(), "/2018-06-01/runtime/invocation/id-0/error");
    assert_eq!(body(&told[0]), r#"{"errorType":"Panic","errorMessage":"the handler panicked"}"#);
    assert_eq!(body(&told[1]), "1");
}

#[tokio::test]
async fn the_context_of_a_handler_ends_with_the_time_of_the_invocation() {
    let ended = format!("{:?}", ctx::DeadlineExceeded.to_string());
    assert_eq!(body(&told(&[r#""wait""#]).await[0]), ended);
}

#[tokio::test]
async fn an_http_answer_is_a_stream_of_its_head_and_its_body() {
    let told = told(&[r#""redirect""#, r#""bytes""#, r#""nothing""#]).await;
    for (request, number) in told.iter().zip(0..) {
        assert_eq!(request.uri().path(), format!("/2018-06-01/runtime/invocation/id-{number}/response"));
        assert_eq!(request.headers()["content-type"], "application/vnd.awslambda.http-integration-response");
        assert_eq!(request.headers()["lambda-runtime-function-response-mode"], "streaming");
        assert_eq!(request.headers()["transfer-encoding"], "chunked");
    }
    let redirect = r#"{"statusCode":302,"headers":{"location":"/api/auth/callback","content-type":"text/plain"},"#
        .to_owned()
        + r#""cookies":["one=1; HttpOnly; Secure","two=2; HttpOnly; Secure"]}"#
        + "\0\0\0\0\0\0\0\0redirect";
    assert_eq!(body(&told[0]), redirect);
    let bytes = br#"{"statusCode":200,"headers":{"content-type":"application/octet-stream"},"cookies":[]}"#;
    assert_eq!(told[1].body(), &[bytes.as_slice(), &[0; 8], &[0, 255, 13, 10, 128]].concat());
    let nothing = r#"{"statusCode":204,"headers":{"content-type":"text/plain"},"cookies":[]}"#.to_owned();
    assert_eq!(body(&told[2]), nothing + "\0\0\0\0\0\0\0\0");
}

#[tokio::test]
async fn an_http_answer_may_be_larger_than_a_value() {
    let told = told(&[r#""large""#]).await;
    let (_, sent) = body(&told[0]).split_once("\0\0\0\0\0\0\0\0").unwrap();
    assert!(sent.len() > 6 * 1024 * 1024 && sent == "한".repeat(3 * 1024 * 1024));
}
