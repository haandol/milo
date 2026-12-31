use fingerprint::fingerprint;
use js::locale_compare;
use jsjson::Value;
use serde::Deserialize;

/// What was recorded for fixed inputs.
#[derive(Deserialize)]
struct Recorded {
    /// Keys in collation order.
    collation: Vec<String>,
    values: Vec<Digested>,
}

#[derive(Deserialize)]
struct Digested {
    value: Value,
    digest: String,
}

fn recorded() -> Recorded {
    jsjson::decode(include_bytes!("../../testdata/typescript-artifacts.json")).unwrap()
}

#[test]
fn keys_collate_as_recorded() {
    let want = recorded().collation;
    let mut got = want.clone();
    fastrand::Rng::with_seed(1).shuffle(&mut got);
    got.sort_by(|a, b| locale_compare(a, b));
    assert_eq!(got, want);
}

#[test]
fn values_have_the_recorded_fingerprints() {
    for item in recorded().values {
        assert_eq!(fingerprint(&item.value).unwrap(), item.digest, "{}", item.value.to_json());
    }
}

#[test]
fn an_objects_fingerprint_does_not_depend_on_its_key_order() {
    let digest = |text: &str| fingerprint(&jsjson::parse(text).unwrap()).unwrap();
    assert_eq!(
        digest(r#"{"b": [{"d": 1, "c": 2}], "a": null, "7": 3}"#),
        digest(r#"{"7":3,"a":null,"b":[{"c":2,"d":1}]}"#)
    );
    assert_ne!(digest(r#"{"a": null}"#), digest("{}"));
}

#[test]
fn negative_zero_is_zero() {
    assert_eq!(fingerprint(&-0.0).unwrap(), fingerprint(&0).unwrap());
}

#[test]
fn a_number_without_a_json_form_has_no_fingerprint() {
    assert!(fingerprint(&f64::NAN).is_err());
    assert!(fingerprint(&jsjson::parse(r#"{"a": [1e400]}"#).unwrap()).is_err());
}
