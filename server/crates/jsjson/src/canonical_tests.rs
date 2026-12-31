use super::*;

#[test]
fn a_process_remembers_a_bounded_number_of_values() {
    let mut remembered = Generations::default();
    for index in 0..=CANONICAL_LIMIT {
        remembered.keep(key(index.to_string().as_bytes()));
    }
    assert!(remembered.current.len() + remembered.previous.len() <= CANONICAL_LIMIT);
    assert!(remembered.current.contains(&key(CANONICAL_LIMIT.to_string().as_bytes())));
}

#[test]
fn a_value_written_back_unchanged_is_remembered_and_another_is_not() {
    let stored = format!(r#"{{"id":"written-again","body":"{}","n":1}}"#, "x".repeat(CANONICAL_MIN));
    let spaced = format!(r#"{{ "id": "spaced", "body": "{}", "n": 1.0 }}"#, "y".repeat(CANONICAL_MIN));
    for text in [&stored, &spaced] {
        assert!(!has(&key(text.as_bytes())));
        crate::stringify(&crate::Raw::from(text.as_str()).into()).unwrap();
    }
    assert!(has(&key(stored.as_bytes())));
    assert!(!has(&key(spaced.as_bytes())));
}
