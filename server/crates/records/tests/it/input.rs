use domain::{Code, Failure};
use jsjson::{JsStr, Object, Value, obj};
use records::input::{bounded_text, optional_positive_integer, positive_integer, strict_object};

fn code<T>(checked: base::Result<T>) -> Option<Code> {
    checked.err()?.find::<Failure>().map(|failure| failure.code)
}

const REFUSED: Option<Code> = Some(Code::InvalidInput);

#[test]
fn an_input_is_an_object_without_a_key_that_is_not_allowed() {
    let input: Value = obj! { "a" => 1 }.into();
    assert_eq!(strict_object(&input, &["a", "b"]).unwrap().number("a"), Some(1.0));
    assert_eq!(code(strict_object(&input, &["b"])), REFUSED);
    for input in [Value::Undefined, Value::Null, "a".into(), Value::Array(vec![])] {
        assert_eq!(code(strict_object(&input, &["a"])), REFUSED);
    }
}

#[test]
fn a_number_is_a_safe_integer_above_zero_and_may_be_left_out_where_it_is_optional() {
    const LARGEST: f64 = 9_007_199_254_740_991.0;
    for number in [1.0, LARGEST] {
        let object = obj! { "n" => number };
        assert_eq!(positive_integer(&object, "n").unwrap(), number);
        assert_eq!(optional_positive_integer(&object, "n").unwrap(), Some(number));
    }
    let refused = [0.0.into(), (-1.0).into(), 1.5.into(), (LARGEST + 1.0).into(), "1".into(), Value::Null];
    for value in refused {
        let object = obj! { "n" => value };
        assert_eq!(code(positive_integer(&object, "n")), REFUSED, "{}", object.to_json());
        assert_eq!(code(optional_positive_integer(&object, "n")), REFUSED, "{}", object.to_json());
    }
    assert_eq!(code(positive_integer(&Object::new(), "n")), REFUSED);
    assert_eq!(optional_positive_integer(&Object::new(), "n").unwrap(), None);
}

#[test]
fn a_text_is_bounded_in_code_points() {
    let text = JsStr::new("\u{1F600}\u{1F600}");
    assert_eq!(bounded_text(Some(text), 1, 2).unwrap(), text);
    for (text, min, max) in [(Some(text), 3, 4), (Some(text), 1, 1), (None, 0, 4)] {
        assert_eq!(code(bounded_text(text, min, max)), REFUSED);
    }
}
