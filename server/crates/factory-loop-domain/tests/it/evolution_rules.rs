use cstore::Cause;
use factory_loop_domain::*;
use jsjson::Value;

use crate::support::*;

#[test]
fn a_reference_names_exactly_one_revision_of_a_record() {
    for case in cases(&FACTORY_LOOP, "refs") {
        let value = case.member("value");
        let reference = parse_ref(value);
        assert_eq!(Value::from(reference.is_some()), *case.member("valid"), "{}", value.to_json());
        if let Some(reference) = reference {
            assert_eq!(Value::from(reference.kind.as_str()), *value.member("kind"));
            assert_eq!(Value::from(reference.id), *value.member("id"));
            assert_eq!(Value::from(reference.revision), *value.member("revision"));
        }
    }
}

#[test]
fn a_requests_basis_is_the_digest_of_its_record_as_stored() {
    for case in cases(&FACTORY_LOOP, "requests") {
        let request = jsjson::parse(case.member("request").as_js().expect("a stored request")).unwrap();
        let basis = request_basis(request.as_object().expect("a request"));
        assert_eq!(basis, text(case.member("basis")), "{}", request.to_json());
    }
}

#[test]
fn only_a_cause_in_the_execution_method_counts_in_a_pattern() {
    let counted: Vec<Cause> =
        Cause::ALL.iter().copied().filter(|cause| exclusion_reason(*cause).is_none()).collect();
    assert_eq!(counted, [Cause::EnvironmentGap, Cause::InstructionIgnored, Cause::WorkflowInefficient]);
}
