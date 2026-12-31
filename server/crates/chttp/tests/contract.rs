use chttp::{SessionResponse, decode, names, validate};

#[test]
fn every_document_compiles_and_nothing_else_is_one() {
    let names: Vec<&str> = names().collect();
    assert_eq!(names.len(), 7, "{names:?}");
    for name in names {
        let verdict = validate(name, b"[]");
        assert!(matches!(verdict, Err(schemaset::Invalid::Broken { .. })), "{name}: {verdict:?}");
    }
    for name in ["../../store/definitions/User", "User", "unknown", ""] {
        assert!(validate(name, b"{}").is_err(), "{name} was taken for a document of the contract");
    }
}

/// The token's length counts UTF-16 code units, as JavaScript counts it.
#[test]
fn a_session_request_counts_the_token_in_utf16() {
    let token = |text: &str, count: usize| format!(r#"{{"token":"{}"}}"#, text.repeat(count));
    for (raw, valid) in [
        (token("x", 1), true),
        (token("a", 8192), true),
        (token("😀", 4096), true),
        (token("😀", 4097), false),
        (token("a", 8193), false),
        (token("", 1), false),
        (r#"{"token":"x","admin":true}"#.to_owned(), false),
        (r#"{"token":1}"#.to_owned(), false),
        (r#"["x"]"#.to_owned(), false),
    ] {
        assert_eq!(validate("sessionRequest", raw.as_bytes()).is_ok(), valid, "{raw:.40}");
    }
}

#[test]
fn reads_the_generated_type() {
    let user = r#"{"user":{"id":"u","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":true,"enabled":true}}"#;
    let response: SessionResponse = decode(user.as_bytes()).unwrap();
    assert_eq!(response.user.name, "U");
    assert!(decode::<SessionResponse>(br#"{"user":{"id":"u"}}"#).is_err(), "a partial user was read");
}
