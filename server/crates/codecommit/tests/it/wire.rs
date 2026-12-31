//! The services' protocols: the queries of STS and IAM with their XML answers, CodeBuild's CBOR and CodeCommit's JSON.

use std::sync::Mutex;

use bytes::Bytes;
use http::{Request, Response};
use httpc::Body;
use jsjson::{JsStr, Object, Value, obj, parse_bytes};

use crate::aws::{Answer, Aws, Call};

/// The text of every error, which nobody may see.
pub const DETAIL: &str = "provider detail must not escape";

/// Answers one request of the SDK as the service it is addressed to does.
pub fn serve(aws: &Mutex<Aws>, request: &Request<Bytes>) -> Result<Response<Body>, httpc::Error> {
    let host = request.uri().host().unwrap();
    let mut aws = aws.try_lock().expect("a test holds the guard");
    let body = request.body();
    match host.split('.').next().unwrap() {
        "sts" => {
            let (name, input) = from_query(body);
            assert_eq!(name, "AssumeRole");
            aws.assumed.push(input);
            let answer = aws.refuse_role.take().map_or_else(|| Ok(session()), Err);
            Ok(query_response(&name, answer))
        }
        "iam" => {
            let (name, input) = from_query(body);
            Ok(query_response(&name, handle(&mut aws, request, &name, input)?))
        }
        "codebuild" => {
            assert_eq!(request.headers()["smithy-protocol"], "rpc-v2-cbor");
            let name = request.uri().path().rsplit('/').next().unwrap();
            let Value::Object(input) = from_cbor(&mut &**body) else { panic!("no input") };
            let (status, answer) = or_error(handle(&mut aws, request, name, input)?);
            let mut body = Vec::new();
            to_cbor(&answer, &mut body);
            let response = Response::builder().status(status).header("smithy-protocol", "rpc-v2-cbor");
            Ok(response.body(Body::from(body)).unwrap())
        }
        _ => {
            let name = request.headers()["x-amz-target"].to_str().unwrap().rsplit('.').next().unwrap();
            let Ok(Value::Object(input)) = parse_bytes(body) else { panic!("no input") };
            let (status, answer) = or_error(handle(&mut aws, request, name, input)?);
            Ok(Response::builder().status(status).body(Body::from(answer.to_json())).unwrap())
        }
    }
}

/// Records the call and answers it, unless its answer is one to lose.
fn handle(aws: &mut Aws, request: &Request<Bytes>, name: &str, input: Object) -> Result<Answer, httpc::Error> {
    let mut members: Vec<_> = input.iter().map(|(name, member)| (name.to_string(), member.clone())).collect();
    members.sort_by(|a, b| a.0.cmp(&b.0));
    aws.calls.push(Call {
        name: name.into(),
        input: members.into_iter().collect(),
        host: request.uri().host().unwrap().into(),
        authorization: request.headers()["authorization"].to_str().unwrap().into(),
    });
    let answer = aws.answer(name, &input);
    if answer.is_ok() && aws.lost.remove(name) {
        return Err(httpc::Error::unanswered(base::err!("the connection broke")));
    }
    Ok(answer)
}

/// The keys of an assumed role.
fn session() -> Value {
    let keys = obj! {
        "AccessKeyId" => "ASIASYNTHETIC",
        "SecretAccessKey" => "synthetic-secret",
        "SessionToken" => "synthetic-session",
        "Expiration" => "2100-01-01T00:00:00Z",
    };
    obj! { "Credentials" => keys }.into()
}

/// The status and the body of an answer of the JSON and the CBOR protocol.
fn or_error(answer: Answer) -> (u16, Value) {
    match answer {
        Ok(output) => (200, output),
        Err("") => (400, obj! { "message" => DETAIL }.into()),
        Err(code) => (400, obj! { "__type" => code, "message" => DETAIL }.into()),
    }
}

/// The action of a query and its settings, of which `X.member.N` are the items of a list.
fn from_query(body: &[u8]) -> (String, Object) {
    let query = uri::parse_query(std::str::from_utf8(body).unwrap()).unwrap();
    let mut input = Object::new();
    for (name, value) in query.iter().filter(|(name, _)| !matches!(*name, "Action" | "Version")) {
        match name.split_once(".member.") {
            Some((list, _)) => {
                let mut items = input.array(list).unwrap_or_default().to_vec();
                items.push(value.into());
                input.set(list, items);
            }
            None => {
                input.set(name, value);
            }
        }
    }
    (query.get("Action").unwrap().to_owned(), input)
}

fn query_response(action: &str, answer: Answer) -> Response<Body> {
    let (status, body) = match answer {
        Ok(output) => {
            let mut result = String::new();
            to_xml(&output, &mut result);
            (200, format!("<{action}Response><{action}Result>{result}</{action}Result></{action}Response>"))
        }
        Err(code) => {
            let error = format!("<Code>{code}</Code><Message>{DETAIL}</Message>");
            (400, format!("<ErrorResponse><Error>{error}</Error></ErrorResponse>"))
        }
    };
    Response::builder().status(status).body(Body::from(body)).unwrap()
}

/// No text the tests answer has a character XML escapes.
fn to_xml(value: &Value, out: &mut String) {
    let mut element = |name: &JsStr, value: &Value| {
        out.push_str(&format!("<{name}>"));
        to_xml(value, out);
        out.push_str(&format!("</{name}>"));
    };
    match value {
        Value::Object(members) => members.iter().for_each(|(name, member)| element(name, member)),
        Value::Array(items) => items.iter().for_each(|item| element(JsStr::new("member"), item)),
        value => out.push_str(&js::string(value).to_string()),
    }
}

/// Writes the values the tests answer. The only number among them is a time.
fn to_cbor(value: &Value, out: &mut Vec<u8>) {
    let head = |kind: u8, length: usize| [kind << 5 | 25, (length >> 8) as u8, length as u8];
    match value {
        Value::Bool(value) => out.push(0xf4 + u8::from(*value)),
        Value::Number(seconds) => {
            out.extend([0xc1, 0xfb]);
            out.extend(seconds.to_be_bytes());
        }
        Value::String(text) => {
            let text = text.to_string();
            out.extend(head(3, text.len()));
            out.extend(text.as_bytes());
        }
        Value::Array(items) => {
            out.extend(head(4, items.len()));
            items.iter().for_each(|item| to_cbor(item, out));
        }
        Value::Object(members) => {
            out.extend(head(5, members.len()));
            for (name, member) in members.iter() {
                to_cbor(&name.into(), out);
                to_cbor(member, out);
            }
        }
        other => panic!("no answer holds {other:?}"),
    }
}

/// Reads the values the SDK sends: texts, lists and maps.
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
        3 => std::str::from_utf8(bytes.split_off(..length).unwrap()).unwrap().into(),
        4 => {
            let mut items = Vec::new();
            while goes_on(bytes, items.len()) {
                items.push(from_cbor(bytes));
            }
            Value::Array(items)
        }
        5 => {
            let mut members = Object::new();
            while goes_on(bytes, members.len()) {
                let name = js::string(&from_cbor(bytes));
                members.set(name, from_cbor(bytes));
            }
            members.into()
        }
        other => panic!("no call holds a value of kind {other}"),
    }
}
