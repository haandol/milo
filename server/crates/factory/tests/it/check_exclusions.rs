use cstore::FactoryCheckVerificationReason;
use factory::check_exclusion_label;
use jsjson::Value;

#[test]
fn every_exclusion_reads_as_it_was_recorded() {
    let recorded =
        jsjson::parse(include_str!("../../testdata/check_exclusions.json")).expect("the recording is JSON");
    let recorded = recorded.as_array().expect("a list");
    assert_eq!(recorded.len(), FactoryCheckVerificationReason::ALL.len());
    for exclusion in recorded.iter().filter_map(Value::as_object) {
        let reason =
            FactoryCheckVerificationReason::parse(&exclusion.text("reason")).expect("a reason of the contract");
        assert_eq!(check_exclusion_label(reason), exclusion.text("label"), "{reason:?}");
    }
}
