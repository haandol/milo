//! What CloudWatch's PromQL API answers to an instant query, read as JavaScript reads the values of JSON.

use jsjson::{JsStr, Value as Json, from_utf16, parse_bytes};

use crate::types::Value;

/// Why a query that got no readable answer has no value.
pub(crate) const UNANSWERED: &str = "CloudWatch 지표를 조회할 수 없습니다.";

/// Reads the body of a successful answer. A value that is unknown because nothing is recorded, or because it is no
/// number, is an answer; what fails is an answer that is none, with what people are told of it, never the provider's
/// text.
pub(crate) fn read(body: &[u8]) -> Result<Value, &'static str> {
    let body = parse_bytes(body.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(body)).map_err(|_| UNANSWERED)?;
    if body.is_null() {
        return Err(UNANSWERED);
    }
    if *body.member("status") != Json::from("success") {
        return Err("CloudWatch 지표 조회가 실패했습니다.");
    }
    let data = body.member("data");
    let kind = data.member("resultType").as_js().and_then(JsStr::to_str);
    match (kind, data.member("result")) {
        (Some("scalar"), Json::Array(pair)) => Ok(number(pair.get(1))),
        (Some("vector"), Json::Array(series)) => match series.as_slice() {
            [] => Ok(Value::Unknown("조회 기간에 기록된 지표가 없습니다.".to_owned())),
            [Json::Null] => Err(UNANSWERED),
            [one] => Ok(number(second(one.member("value")).as_ref())),
            _ => Ok(Value::Unknown("지표가 한 값으로 모이지 않았습니다.".to_owned())),
        },
        _ => Err("CloudWatch 지표 응답 형식을 확인할 수 없습니다."),
    }
}

/// `value[1]`: the element of an array, the code unit of a string or the member of an object.
fn second(value: &Json) -> Option<Json> {
    match value {
        Json::Array(elements) => elements.get(1).cloned(),
        Json::String(text) => text.to_utf16().get(1).map(|unit| from_utf16(&[*unit]).into()),
        Json::Object(object) => object.get("1").cloned(),
        _ => None,
    }
}

fn number(written: Option<&Json>) -> Value {
    match written.and_then(Json::as_js).and_then(finite_number) {
        Some(number) => Value::Known(number),
        None => Value::Unknown("지표 값을 계산할 수 없습니다.".to_owned()),
    }
}

/// The finite number a text writes, as JavaScript's `Number(text)` reads it: surrounding white space ignored, nothing as
/// zero, and decimal, hexadecimal, octal and binary literals.
fn finite_number(text: &JsStr) -> Option<f64> {
    let text = text.trim().to_str()?;
    let number = match text.as_bytes() {
        [] => 0.0,
        [b'0', b'x' | b'X', ..] => integer(&text[2..], 16)?,
        [b'0', b'o' | b'O', ..] => integer(&text[2..], 8)?,
        [b'0', b'b' | b'B', ..] => integer(&text[2..], 2)?,
        // The standard library also reads the names of the infinities and of NaN.
        written if written.iter().all(|byte| matches!(byte, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-')) => {
            text.parse().ok()?
        }
        _ => return None,
    };
    number.is_finite().then_some(number)
}

fn integer(digits: &str, radix: u32) -> Option<f64> {
    // The standard library also reads a sign.
    if digits.starts_with('+') {
        None
    } else {
        u128::from_str_radix(digits, radix).ok().map(|number| number as f64)
    }
}
