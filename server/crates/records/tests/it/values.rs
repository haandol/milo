use jsjson::{Object, Value, obj};
use records::{same, string_list, unique};

fn parsed(text: &str) -> Value {
    jsjson::parse(text).unwrap()
}

#[test]
fn two_records_are_the_same_whatever_the_order_of_their_members() {
    for (a, b) in [
        (r#"{"a":1,"b":{"c":[1,"x"],"d":null}}"#, r#"{"b":{"d":null,"c":[1,"x"]},"a":1}"#),
        ("[]", "[]"),
        ("1", "1.0"),
        ("null", "null"),
    ] {
        assert!(same(&parsed(a), &parsed(b)), "{a} and {b}");
    }
    for (a, b) in [
        ("[1,2]", "[2,1]"),
        ("[1]", "[1,1]"),
        (r#"{"a":1}"#, r#"{"a":2}"#),
        (r#"{"a":1}"#, r#"{"a":1,"b":2}"#),
        // Null is a value; only undefined is as good as absent.
        (r#"{"a":null}"#, "{}"),
        (r#"{"x":null,"y":1}"#, r#"{"y":1,"z":null}"#),
        ("{}", "[]"),
        (r#""1""#, "1"),
        ("false", "null"),
    ] {
        assert!(!same(&parsed(a), &parsed(b)), "{a} and {b}");
        assert!(!same(&parsed(b), &parsed(a)), "{b} and {a}");
    }
}

#[test]
fn an_undefined_member_is_as_good_as_absent() {
    let with_undefined: Value = obj! { "a" => 1, "b" => Value::Undefined }.into();
    assert!(same(&with_undefined, &parsed(r#"{"a":1}"#)));
    assert!(same(&parsed(r#"{"a":1}"#), &with_undefined));
    assert!(!same(&with_undefined, &parsed(r#"{"a":1,"b":2}"#)));
}

#[test]
fn a_list_of_strings_leaves_out_everything_else() {
    assert_eq!(string_list(&parsed(r#"["a",1,null,"b",["c"],{"d":"e"},""]"#)), ["a", "b", ""]);
    assert_eq!(string_list(&parsed(r#"["\ud800"]"#)), ["\u{fffd}"]);
    for value in [parsed(r#""a""#), parsed(r#"{"0":"a"}"#), Value::Null, Object::new().into()] {
        assert!(string_list(&value).is_empty(), "{}", value.to_json());
    }
}

#[test]
fn unique_texts_keep_their_first_place() {
    let texts = ["b", "a", "b", "c", "a"].map(str::to_owned);
    assert_eq!(unique(texts), ["b", "a", "c"]);
}
