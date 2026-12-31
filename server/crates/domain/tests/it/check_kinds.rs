use cstore::CheckKind;
use domain::{CHECK_KINDS, registered_check, stored_check};

#[test]
fn a_stored_check_without_a_kind_reads_and_converts_unchanged() {
    let text = r#"{"command":["npm","test"],"name":"unit"}"#;
    let stored: cstore::DevelopmentCheck = jsjson::decode(text.as_bytes()).unwrap();
    assert_eq!(stored.kind, None);
    let registered = registered_check(&stored);
    assert_eq!(registered.kind, None);
    assert_eq!(jsjson::encode(&stored_check(&registered)).unwrap(), text);
}

#[test]
fn a_check_keeps_its_kind_and_time_limit_in_both_contracts() {
    assert_eq!(CHECK_KINDS.len(), CheckKind::ALL.len());
    for kind in CHECK_KINDS {
        let stored = cstore::DevelopmentCheck {
            name: "lint".to_owned(),
            command: vec!["x".to_owned()],
            kind: Some(kind),
            timeout_ms: Some(60_000.0),
        };
        let registered = registered_check(&stored);
        assert_eq!((registered.kind.unwrap().as_str(), registered.timeout_ms), (kind.as_str(), Some(60_000)));
        assert_eq!(stored_check(&registered), stored);
    }
}
