use crate::judgement;

const ABSENT: &str = r#"{"path":"MILO.md","status":"absent","problems":[],"ignored":[],"adjusted":[]}"#;
const VALID: &str = r#"{"path":"MILO.md","status":"valid","problems":[],"ignored":[],"adjusted":[]}"#;

#[test]
fn an_absent_file_and_an_empty_one_are_told_apart() {
    assert_eq!(judgement(b"MILO.md", 7, true), ABSENT);
    assert_eq!(judgement(b"MILO.md", 7, false), VALID);
}

#[test]
fn the_content_starts_where_the_path_ends() {
    assert_eq!(
        judgement(b"MILO.md---\nunknown: 1\n---\nWork.", 7, false),
        VALID.replace("[],\"adj", "[\"unknown\"],\"adj")
    );
}
