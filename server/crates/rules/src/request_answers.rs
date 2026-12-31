//! How the answers recorded on a request become part of its text.

use base::Result;
use domain::Code;
use jsjson::{JsStr, JsString, Object, Value};

/// A request's source text with its recorded answers appended as ordinary request text, so later analysis receives them
/// as fixed, untrusted input: the source text alone without answers, otherwise the text, a blank line, "---" and a
/// blank line, then each answer under its number from 1, the answering actor and its time, then its questions and its
/// body, one line each.
///
/// The answers are the request's stored ones as JSON objects (`actorId`, `at`, `questions`, `body`); one that is not an
/// object fails as [`Code::InternalError`].
pub fn body_with_answers(source_body: impl AsRef<JsStr>, answers: &[Value]) -> Result<JsString> {
    let mut body = source_body.as_ref().to_owned();
    if !answers.is_empty() {
        body.push_str("\n\n---\n");
    }
    for (index, answer) in answers.iter().enumerate() {
        append_answer(&mut body, index + 1, answer.as_object().ok_or(Code::InternalError)?);
    }
    Ok(body)
}

fn append_answer(body: &mut JsString, number: usize, answer: &Object) {
    let text = |name: &str| answer.string(name).unwrap_or(JsStr::new(""));
    let at = js::iso_string(answer.number("at").unwrap_or_default());
    body.push_str(format!("\n### 추가 확인 답변 {number} ("));
    body.push_str(text("actorId"));
    body.push_str(format!(", {at})\n질문:"));
    for question in answer.array("questions").unwrap_or_default() {
        body.push_str("\n- ");
        body.push_str(question.as_js().unwrap_or(JsStr::new("")));
    }
    body.push_str("\n답변:\n");
    body.push_str(text("body"));
}
