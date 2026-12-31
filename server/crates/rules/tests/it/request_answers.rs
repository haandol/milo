use domain::{Code, code_of};
use jsjson::{JsString, Value, arr, from_utf16, obj};
use rules::request_answers::body_with_answers;

use crate::support::recorded;

#[test]
fn answers_follow_the_source_text_numbered_with_their_actor_time_questions_and_body() {
    let recording = recorded("answers.json");
    let cases = recording.as_array().expect("cases");
    assert!(!cases.is_empty());
    for case in cases.iter().filter_map(Value::as_object) {
        let source = case.string("sourceBody").expect("a source text");
        let body = body_with_answers(source, case.array("answers").expect("answers")).expect("recorded answers");
        assert_eq!(Some(&*body), case.string("body"), "{}", case.text("name"));
    }
}

#[test]
fn an_answer_that_is_not_a_recorded_object_makes_no_text() {
    for answers in [["text".into()], [Value::Null], [arr![]]] {
        let error = body_with_answers("body", &answers).expect_err("a malformed answer was written");
        assert_eq!(code_of(&error), Code::InternalError, "{answers:?}");
    }
}

#[test]
fn half_a_surrogate_pair_of_an_answer_stays_as_it_is_stored() {
    let half = from_utf16(&[0xD83D]);
    let answer = obj! { "actorId" => "u1", "at" => 0, "questions" => arr![], "body" => &half };
    let body: JsString = body_with_answers(&half, &[answer.into()]).expect("a recorded answer");
    assert!(body.starts_with(&half) && body.ends_with(&half), "{body:?}");
}
