use jsjson::Value;

use crate::timezone::is_time_zone;

/// `testdata/zones.json` holds what `Intl.DateTimeFormat` answers for every zone name in three letter cases, UTC offsets
/// of every shape and names it refuses (`testdata/zones.ts`).
#[test]
fn time_zones_are_judged_as_intl_judges_them() {
    let recorded = jsjson::parse(include_str!("../testdata/zones.json")).expect("the recording is JSON");
    let probes = recorded.as_array().expect("a list");
    assert!(probes.len() >= 2000, "{} probes", probes.len());
    for probe in probes.iter().filter_map(Value::as_object) {
        let zone = probe.text("zone");
        assert_eq!(Some(is_time_zone(&zone)), probe.bool("valid"), "{zone:?}");
    }
}
