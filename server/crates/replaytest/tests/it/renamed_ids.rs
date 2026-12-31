use replaytest::{KINDS, Records, RenamedIds};
use store::Kind;

fn records<const N: usize>(records: [(Kind, &str, &str); N]) -> Records {
    let mut all = Records::default();
    for (kind, id, members) in records {
        all.insert(kind, id.to_owned(), format!(r#"{{"id":"{id}",{members}}}"#));
    }
    all
}

/// The differences of the records once their ids are matched.
fn differences(before: &Records, after: &Records, recorded: &Records) -> Vec<String> {
    let ids = RenamedIds::between(&KINDS, before, after, recorded);
    after.renamed(&ids).differences(recorded, &KINDS)
}

#[test]
fn a_record_that_names_a_new_one_is_matched_after_it() {
    let before = records([(Kind::Users, "admin", r#""name":"Admin""#)]);
    let after = records([
        (Kind::Users, "admin", r#""name":"Admin""#),
        (Kind::Runs, "run-a", r#""requestId":"request-a""#),
        (Kind::Runs, "run-b", r#""requestId":"request-b""#),
        (Kind::Requests, "request-a", r#""title":"first""#),
        (Kind::Requests, "request-b", r#""title":"second""#),
    ]);
    let recorded = records([
        (Kind::Users, "admin", r#""name":"Admin""#),
        (Kind::Runs, "1", r#""requestId":"3""#),
        (Kind::Runs, "2", r#""requestId":"4""#),
        (Kind::Requests, "3", r#""title":"second""#),
        (Kind::Requests, "4", r#""title":"first""#),
    ]);
    let ids = RenamedIds::between(&KINDS, &before, &after, &recorded);
    assert_eq!(ids.applied("run-a run-b request-a request-b admin"), "2 1 4 3 admin");
    assert_eq!(ids.reversed().applied("4"), "request-a");
    assert_eq!(differences(&before, &after, &recorded), Vec::<String>::new());
}

#[test]
fn the_last_new_record_of_a_kind_is_compared_with_the_recorded_one() {
    let after = records([(Kind::Runs, "ours", r#""status":"failed""#)]);
    let recorded = records([(Kind::Runs, "1", r#""status":"succeeded""#)]);
    assert_eq!(
        differences(&Records::default(), &after, &recorded),
        ["runs 1:\n got {\"id\":\"1\",\"status\":\"failed\"}\nwant {\"id\":\"1\",\"status\":\"succeeded\"}"]
    );
}

#[test]
fn a_recorded_record_stands_for_one_new_record() {
    let after =
        records([(Kind::Runs, "run-a", r#""status":"queued""#), (Kind::Runs, "run-b", r#""status":"queued""#)]);
    let recorded = records([(Kind::Runs, "1", r#""status":"queued""#)]);
    assert_eq!(
        differences(&Records::default(), &after, &recorded),
        [r#"runs run-b was written, which no recorded call did: {"id":"run-b","status":"queued"}"#]
    );
}

#[test]
fn a_new_record_that_several_recorded_ones_read_like_stays_unmatched() {
    let queued = r#""status":"queued""#;
    let after = records([(Kind::Runs, "run-a", queued), (Kind::Runs, "run-b", queued)]);
    let recorded = records([(Kind::Runs, "1", queued), (Kind::Runs, "2", queued)]);
    let ids = RenamedIds::between(&KINDS, &Records::default(), &after, &recorded);
    assert_eq!((ids.get("run-a"), ids.get("run-b")), (None, None));
}

#[test]
fn a_record_the_call_did_not_write_is_missing() {
    let recorded = records([(Kind::Runs, "1", r#""status":"queued""#)]);
    assert_eq!(
        differences(&recorded, &Records::default(), &recorded),
        [r#"runs 1 was not written: {"id":"1","status":"queued"}"#]
    );
}

#[test]
fn credentials_sealed_anew_are_matched() {
    let connection = |credential: &str| format!(r#""connection":{{"credentialId":"{credential}"}}"#);
    let before = records([(Kind::Projects, "kept", &connection("sealed-0"))]);
    let after = records([
        (Kind::Projects, "kept", &connection("sealed-a")),
        (Kind::Projects, "new", &connection("sealed-b")),
    ]);
    let recorded = records([
        (Kind::Projects, "kept", &connection("sealed-1")),
        (Kind::Projects, "2", &connection("sealed-3")),
    ]);
    assert_eq!(differences(&before, &after, &recorded), Vec::<String>::new());

    // The credential a project already had is no new one: a call that keeps it differs.
    let after = records([
        (Kind::Projects, "kept", &connection("sealed-0")),
        (Kind::Projects, "new", &connection("sealed-b")),
    ]);
    let differences = differences(&before, &after, &recorded);
    assert_eq!(differences.len(), 1, "{differences:?}");
    assert!(differences[0].starts_with("projects kept:"), "{differences:?}");
}

#[test]
fn a_new_connection_is_matched_with_its_credential() {
    let connection = |scope: &str, credential: &str| format!(r#""scope":"{scope}","credentialId":"{credential}""#);
    let after = records([
        (Kind::EventConnections, "ours-a", &connection("team/one", "sealed-a")),
        (Kind::EventConnections, "ours-b", &connection("team/two", "sealed-b")),
    ]);
    let recorded = records([
        (Kind::EventConnections, "1", &connection("team/two", "sealed-1")),
        (Kind::EventConnections, "2", &connection("team/one", "sealed-2")),
    ]);
    let ids = RenamedIds::between(&[Kind::EventConnections], &Records::default(), &after, &recorded);
    assert_eq!(ids.applied("ours-a sealed-a ours-b sealed-b"), "2 sealed-2 1 sealed-1");
}
