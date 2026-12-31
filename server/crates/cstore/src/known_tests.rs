use super::*;

/// What is remembered stays bounded however many bodies a process reads.
#[test]
fn remembers_a_bounded_number_of_bodies() {
    let bodies = StoredBodies::default();
    for place in 0..=LIMIT {
        bodies.add(stored_key("operations", place.to_string().as_bytes()));
    }
    {
        let bodies = bodies.0.lock().unwrap();
        assert!(bodies.current.len() + bodies.previous.len() <= LIMIT);
    }
    assert!(bodies.has(&stored_key("operations", LIMIT.to_string().as_bytes())));
}

#[test]
fn only_accepted_bodies_are_remembered() {
    let user = |rest: &str| {
        format!(
            r#"{{"id":"u-remembered","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":false{rest}}}"#
        )
    };
    let (accepted, refused) = (user(r#","enabled":true"#), user(""));
    for _ in 0..2 {
        assert!(validate("users", accepted.as_bytes()).is_ok());
        assert!(validate("users", refused.as_bytes()).is_err());
    }
    assert!(VALID.has(&stored_key("users", accepted.as_bytes())));
    assert!(!VALID.has(&stored_key("users", refused.as_bytes())));
}

/// A pass reads the same records again and again: one that is known whole is answered without parsing it, and one with
/// members to prune is pruned every time.
#[test]
fn only_bodies_known_whole_are_remembered_as_stored() {
    let user = |rest: &str| {
        Bytes::from(format!(
            r#"{{"id":"u-as-stored","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"name":"U","operator":false,"enabled":true{rest}}}"#
        ))
    };
    let (whole, later) = (user(""), user(r#","nickname":"x""#));
    for _ in 0..2 {
        assert_eq!(known("users", whole.clone()), whole);
        assert_eq!(known("users", later.clone()), whole);
    }
    assert!(AS_STORED.has(&stored_key("users", &whole)));
    assert!(!AS_STORED.has(&stored_key("users", &later)));
}
