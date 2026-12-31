use crate::replay::normalized_body;

#[test]
fn only_what_a_provider_answered_is_compared_without_its_order() {
    let body = r#"{"pulls":[{"id":"p","remote":{"b":1,"a":{"d":1,"c":2}},"z":{"b":1,"a":2}}],"operations":[{"id":"o","result":"{\"b\":1,\"a\":2}"}],"remote":{"b":1,"a":2}}"#;
    let normalized = r#"{"pulls":[{"id":"p","remote":{"a":{"c":2,"d":1},"b":1},"z":{"b":1,"a":2}}],"operations":[{"id":"o","result":"{\"a\":2,\"b\":1}"}],"remote":{"b":1,"a":2}}"#;
    assert_eq!(normalized_body(body), normalized);
    assert_eq!(normalized_body("no JSON"), "no JSON");
}
