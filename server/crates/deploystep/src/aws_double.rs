//! AWS as the steps' clients reach it, in this process: a double answers each call by the operation's name and its input.

use std::sync::{Arc, Mutex};

use awsconf::{Credentials, SdkConfig};
use bytes::Bytes;
use http::{Request, Response};
use httpc::Body;
use serde_json::{Map, Value, json};

pub(crate) const REGION: &str = "ap-northeast-1";

/// What a service answers a call: its output, or the code of its error.
pub(crate) type Answer = Result<Value, &'static str>;

pub(crate) trait Service: Send + 'static {
    fn call(&mut self, operation: &str, input: &Value) -> Answer;
}

/// The configuration of clients whose calls `service` answers.
pub(crate) fn config(service: &Arc<Mutex<impl Service>>) -> SdkConfig {
    let service = service.clone();
    let client = awsconf::http_client(move |request: Request<Bytes>| {
        std::future::ready(Ok(answer(&mut *service.lock().unwrap(), &request)))
    });
    awsconf::with_credentials(REGION, Credentials::new("an-id", "a-key", None, None, "test"), client)
}

/// The operation is the end of the target header, and of the path where the protocol has no such header.
fn answer(service: &mut impl Service, request: &Request<Bytes>) -> Response<Body> {
    let target = request.headers().get("x-amz-target").map(|target| target.to_str().unwrap());
    let operation = target.unwrap_or(request.uri().path()).rsplit(['.', '/']).next().unwrap();
    let is_cbor = request.headers().get("smithy-protocol").is_some_and(|protocol| protocol == "rpc-v2-cbor");
    let input = match request.body().as_ref() {
        b"" => json!({}),
        body if is_cbor => from_cbor(&mut &*body),
        body => serde_json::from_slice(body).unwrap(),
    };
    let answer = service.call(operation, &input);
    let mut response = Response::builder().status(if answer.is_ok() { 200 } else { 400 });
    if let Err(code) = answer {
        response = response.header("x-amzn-errortype", code);
    }
    let output = answer.unwrap_or_else(|code| json!({ "__type": code }));
    if !is_cbor {
        return response.body(Body::from(output.to_string())).unwrap();
    }
    let mut body = Vec::new();
    to_cbor(&output, &mut body);
    response.header("smithy-protocol", "rpc-v2-cbor").body(Body::from(body)).unwrap()
}

/// The kinds of CBOR values the tests write and the clients send.
fn to_cbor(value: &Value, out: &mut Vec<u8>) {
    let head = |kind: u8, length: usize| [kind << 5 | 25, (length >> 8) as u8, length as u8];
    match value {
        Value::String(text) => {
            out.extend(head(3, text.len()));
            out.extend(text.as_bytes());
        }
        Value::Array(items) => {
            out.extend(head(4, items.len()));
            items.iter().for_each(|item| to_cbor(item, out));
        }
        Value::Object(members) => {
            out.extend(head(5, members.len()));
            for (name, member) in members {
                to_cbor(&Value::from(name.as_str()), out);
                to_cbor(member, out);
            }
        }
        other => panic!("no answer holds {other}"),
    }
}

fn from_cbor(bytes: &mut &[u8]) -> Value {
    const END: u8 = 0xff;
    let first = *bytes.split_off_first().unwrap();
    let length = match first & 31 {
        short @ 0..24 => usize::from(short),
        24 => usize::from(*bytes.split_off_first().unwrap()),
        25 => bytes.split_off(..2).unwrap().iter().fold(0, |length, byte| length << 8 | usize::from(*byte)),
        31 => usize::MAX,
        other => panic!("a length of kind {other}"),
    };
    let goes_on = |bytes: &mut &[u8], read: usize| {
        let ended = length == usize::MAX && bytes[0] == END;
        if ended {
            bytes.split_off_first();
        }
        !ended && read < length
    };
    match first >> 5 {
        3 => Value::from(std::str::from_utf8(bytes.split_off(..length).unwrap()).unwrap()),
        4 => {
            let mut items = Vec::new();
            while goes_on(bytes, items.len()) {
                items.push(from_cbor(bytes));
            }
            Value::from(items)
        }
        5 => {
            let mut members = Map::new();
            while goes_on(bytes, members.len()) {
                let name = from_cbor(bytes).as_str().unwrap().to_owned();
                members.insert(name, from_cbor(bytes));
            }
            Value::from(members)
        }
        other => panic!("no call holds a value of kind {other}"),
    }
}
