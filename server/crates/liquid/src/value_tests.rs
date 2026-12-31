use super::{MAX_DEPTH, Value, number_of, number_text, slice};

#[test]
fn a_text_is_read_as_javascript_reads_a_number() {
    for (text, number) in [
        ("", 0.0),
        (" \n\u{FEFF}", 0.0),
        (" 12 ", 12.0),
        ("+4", 4.0),
        ("-0.5", -0.5),
        (".5", 0.5),
        ("5.", 5.0),
        ("1e3", 1000.0),
        ("1E-2", 0.01),
        ("1e400", f64::INFINITY),
        ("-Infinity", f64::NEG_INFINITY),
        ("0x1F", 31.0),
        ("0B101", 5.0),
        ("0o17", 15.0),
        // A tie between two numbers goes to the even one, and a digit beyond it up.
        ("0x20000000000001", 9_007_199_254_740_992.0),
        ("0x20000000000003", 9_007_199_254_740_996.0),
        ("0x200000000000010000000001", 9_007_199_254_740_994.0 * 2f64.powi(40)),
    ] {
        assert_eq!(number_of(text.as_ref()), number, "{text:?}");
    }
    assert!(number_of("-0".as_ref()).is_sign_negative());
    assert_eq!(number_of(format!("0x1{}", "0".repeat(300)).as_str().as_ref()), f64::INFINITY);
    let none =
        ["abc", "1 2", "1_000", "inf", "nan", "infinity", "+-1", ".", "e3", "1e", "0x", "0xg", "-0x1", "0b2", "٣"];
    for text in none {
        assert!(number_of(text.as_ref()).is_nan(), "{text:?}");
    }
}

#[test]
fn a_number_is_written_as_javascript_writes_it() {
    for (number, text) in [
        (0.0, "0"),
        (-0.0, "0"),
        (1.5, "1.5"),
        (-42.0, "-42"),
        (0.1 + 0.2, "0.30000000000000004"),
        (9_007_199_254_740_993.0, "9007199254740992"),
        (1e20, "100000000000000000000"),
        (1e21, "1e+21"),
        (-1.5e21, "-1.5e+21"),
        (0.000001, "0.000001"),
        (0.00000123, "0.00000123"),
        (1e-7, "1e-7"),
        (5e-324, "5e-324"),
        (123_456_789_012_345_680_000.0, "123456789012345680000"),
        (f64::NAN, "NaN"),
        (f64::NEG_INFINITY, "-Infinity"),
    ] {
        assert_eq!(number_text(number), text);
    }
}

/// A `Set` holds a value once: numbers by their value, lists only as themselves.
#[test]
fn a_value_is_identified_as_a_set_tells_it() {
    let same = |a: &Value, b: &Value| a.identity() == b.identity();
    let number = |number: f64| Value::from(number);
    assert!(same(&number(0.0), &number(-0.0)));
    assert!(same(&number(f64::NAN), &number(-f64::NAN)));
    assert!(!same(&number(1.0), &"1".into()));
    assert!(same(&"a".into(), &"a".into()));
    assert!(!same(&Value::Undefined, &Value::Null));
    let list = Value::array(vec![]).unwrap();
    assert!(same(&list, &list.clone()));
    assert!(!same(&list, &Value::array(vec![]).unwrap()));
}

#[test]
fn a_value_holds_no_more_levels_than_the_limit() {
    let mut value = Value::array(vec![]).unwrap();
    for _ in 1..MAX_DEPTH {
        value = Value::array(vec![Value::Null, value]).unwrap();
    }
    assert!(Value::array(vec![value.clone()]).is_err());
    assert!(Value::object(vec![("name", value)]).is_err());
}

#[test]
fn a_slice_counts_from_the_end_below_0() {
    let items: Vec<Value> = [0.0, 1.0, 2.0, 3.0].map(Value::from).into();
    let part =
        |start: Value, end: Value| slice(&items, &start, &end).iter().map(Value::to_number).collect::<Vec<_>>();
    assert_eq!(part(1.0.into(), Value::Undefined), [1.0, 2.0, 3.0]);
    assert_eq!(part((-2.0).into(), (-1.0).into()), [2.0]);
    assert_eq!(part("1".into(), "x".into()), []);
    assert_eq!(part(3.0.into(), 1.0.into()), []);
    assert_eq!(part((-9.0).into(), 1e300.into()), [0.0, 1.0, 2.0, 3.0]);
    assert_eq!(part(f64::NEG_INFINITY.into(), Value::Null), []);
}
