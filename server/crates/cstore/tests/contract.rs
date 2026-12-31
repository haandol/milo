use cstore::{Operation, User, check, decode, kinds, known, validate};

/// An operation record whose tier write is a tier label, with extra members spliced in: at the record's top level and
/// inside the tier write.
fn operation(top: &str, tier_write: &str) -> String {
    format!(
        r#"{{"id":"o","projectId":"p","revision":1,"createdAt":1,"updatedAt":1,"key":"k","kind":"tier_label","actorId":"a","targetId":"t","state":"sent","fingerprint":"f","result":null,"transmissionStarted":true,"tierWrite":{{"kind":"tier_label","tier":"low"{tier_write}}}{top}}}"#
    )
}

fn read(kind: &str, body: &str) -> String {
    String::from_utf8(known(kind, body.to_owned().into()).to_vec()).unwrap()
}

fn valid(kind: &str, body: &str) -> bool {
    validate(kind, body.as_bytes()).is_ok()
}

#[test]
fn leaves_a_valid_record_as_stored() {
    let stored = operation("", "");
    assert_eq!(validate("operations", stored.as_bytes()), Ok(()));
    for _ in 0..2 {
        assert_eq!(read("operations", &stored), stored);
    }
}

/// What a later release added, at any depth, is gone from the record read; everything else stays, in order.
#[test]
fn drops_the_members_a_later_release_added() {
    let later = operation(r#","costEstimate":{"usd":1}"#, r#","labelColor":"green""#);
    assert!(!valid("operations", &later));
    for _ in 0..2 {
        assert_eq!(read("operations", &later), operation("", ""));
    }
    assert_eq!(decode::<Operation>(read("operations", &later).as_bytes()).unwrap().key, "k");
}

/// A union member is pruned by the branch its discriminator names: a member another branch knows is still unknown in
/// this one.
#[test]
fn prunes_a_union_by_the_branch_it_is() {
    // `digest` belongs to the tier comment branch, not to a tier label's.
    assert_eq!(read("operations", &operation("", r#","digest":"d""#)), operation("", ""));
    let comment = |extra: &str| {
        operation("", "").replace(
            r#"{"kind":"tier_label","tier":"low"}"#,
            &format!(r#"{{"kind":"tier_comment","digest":"d","shows":true{extra}}}"#),
        )
    };
    assert_eq!(read("operations", &comment(r#","tier":"low""#)), comment(""));
    assert!(valid("operations", &comment("")));
}

/// A check of a login is one of an element, a text or a path, and the first of these goes by two names.
#[test]
fn keeps_the_text_or_path_of_a_check_with_a_later_member() {
    let profile =
        |check: &str| format!(r#"{{"id":"p","factory":{{"uiTest":{{"login":{{"success":{{{check}}}}}}}}}}}"#);
    let target = r#""kind":"visible","target":{"by":"name","name":"Home"}"#;
    for check in [r#""kind":"text","text":"Welcome""#, r#""kind":"path","route":"/home""#, target] {
        assert_eq!(read("profiles", &profile(&format!(r#"{check},"within":5"#))), profile(check));
    }
}

/// Another fault than an unknown member is left for the reader to refuse.
#[test]
fn keeps_every_other_fault() {
    let user = |rest: &str| {
        format!(
            r#"{{"id":"u","projectId":"installation","createdAt":1,"updatedAt":1,"name":"U","operator":false{rest}}}"#
        )
    };
    let missing = user(r#","revision":1,"nickname":"x""#);
    let read_back = read("users", &missing);
    assert!(!read_back.contains("nickname") && !valid("users", &read_back));
    let wrong = user(r#","revision":"1","enabled":true"#);
    assert_eq!(read("users", &wrong), wrong);
    assert!(!valid("users", &wrong));
    for body in ["not json", "[]"] {
        assert_eq!(read("users", body), body);
    }
    assert_eq!(read("definitions/User", &missing), missing, "a name that is no kind was pruned");
}

/// A member the contract leaves open is kept, whether or not the record is valid.
#[test]
fn keeps_a_member_the_contract_leaves_open() {
    let period = |rest: &str| {
        format!(
            r#"{{"id":"pp","projectId":"p","revision":1,"createdAt":1,"updatedAt":1,"trigger":"schedule","from":null,"to":2,"requestIds":[],"outcome":"nothing","evaluated":[],"unevaluated":["r"],"reviewId":null,"unevaluatedReasons":{{"r":"allowance"}}{rest}}}"#
        )
    };
    assert!(valid("patternPeriods", &period("")));
    assert_eq!(read("patternPeriods", &period("")), period(""));
    assert_eq!(read("patternPeriods", &period(r#","later":true"#)), period(""));
}

#[test]
fn writes_no_unknown_member() {
    assert!(check("operations", operation("", "").as_bytes()).is_ok());
    for body in [operation(r#","costEstimate":1"#, ""), operation("", r#","labelColor":"green""#)] {
        assert!(check("operations", body.as_bytes()).is_err(), "{body}");
    }
}

/// Every record kind has a document and a type, and nothing else is taken for one.
#[test]
fn every_kind_has_a_document_and_a_type() {
    let mut typed = cstore::TYPED.to_vec();
    typed.sort_unstable();
    assert_eq!(kinds(), typed);
    assert!(typed.contains(&"runs"));
    for kind in kinds() {
        assert!(
            validate(kind, b"{}").is_err_and(|error| matches!(error, schemaset::Invalid::Broken { .. })),
            "{kind} does not compile"
        );
    }
    for name in ["definitions/Run", "Run", "unknown", ""] {
        assert!(validate(name, b"{}").is_err(), "{name} was taken for a record kind");
    }
}

#[test]
fn refuses_a_malformed_record() {
    let user = |rest: &str| {
        format!(
            r#"{{"id":"u","projectId":"installation","createdAt":1,"updatedAt":1,"name":"U","operator":false{rest}}}"#
        )
    };
    let decoded: User = decode(user(r#","revision":1,"enabled":true"#).as_bytes()).unwrap();
    assert_eq!((decoded.name.as_str(), decoded.revision, decoded.enabled), ("U", 1.0, true));
    for rest in [
        r#","revision":1,"enabled":true,"token":"x""#,
        r#","revision":1"#,
        r#","revision":"1","enabled":true"#,
        // A number a double cannot hold, which would be stored as null.
        r#","revision":1e400,"enabled":true"#,
    ] {
        assert!(decode::<User>(user(rest).as_bytes()).is_err(), "{rest}");
    }
}
