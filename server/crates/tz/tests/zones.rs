use tz::{UnknownZone, load, valid};

const JULY: i64 = 1_782_907_200_000; // 2026-07-01T12:00:00Z

#[test]
fn reads_a_zone_from_the_embedded_database() {
    assert_eq!(load("Asia/Seoul").unwrap().offset(JULY), 9 * 3600);
    assert_eq!(load("UTC").unwrap().offset(JULY), 0);
    let new_york = load("America/New_York").unwrap();
    // The clocks went back at 2026-11-01T06:00:00Z.
    assert_eq!((new_york.offset(1_793_512_799_999), new_york.offset(1_793_512_800_000)), (-4 * 3600, -5 * 3600));
    // The rule holds past the database's explicit transitions.
    assert_eq!(new_york.offset(4_118_040_000_000), -4 * 3600);
    assert_eq!(new_york.local(JULY), JULY - 4 * 3_600_000);
}

/// JavaScript's dates run to the year 275760, past every calendar library's last year.
#[test]
fn a_zone_keeps_its_rule_in_every_later_year() {
    let new_york = load("America/New_York").unwrap();
    let years = |count: i64| count / 400 * 146_097 * 86_400_000;
    for later in [7_600, 8_000, 273_600] {
        let at = JULY + years(later);
        assert_eq!(
            (new_york.offset(at), new_york.offset(at + 184 * 86_400_000)),
            (-4 * 3600, -5 * 3600),
            "{later}"
        );
        let turn = 1_793_512_800_000 + years(later);
        assert_eq!((new_york.offset(turn - 1), new_york.offset(turn)), (-4 * 3600, -5 * 3600), "{later}");
    }
    assert!([-4 * 3600, -5 * 3600].contains(&new_york.offset(i64::MAX)));
    assert_eq!(new_york.offset(i64::MIN), new_york.offset(-8_640_000_000_000_000));
}

fn pairs(text: &str) -> Vec<(String, String)> {
    jsjson::decode(text.as_bytes()).unwrap()
}

/// Every name ICU takes is read, in any ASCII letter case, as the zone ICU reads for it; the names whose data the
/// database does not hold are refused, as is every name ICU refuses.
#[test]
fn reads_the_names_icu_takes_as_the_zones_icu_reads() {
    let zones = pairs(include_str!("../data/zones.json"));
    assert!(zones.len() > 500);
    for (name, canonical) in zones {
        for spelling in [name.clone(), name.to_lowercase(), name.to_uppercase()] {
            let (got, want) = (load(&spelling).unwrap(), load(&canonical).unwrap());
            assert_eq!(got.offset(JULY), want.offset(JULY), "{spelling} reads as {canonical}");
            assert!(valid(&spelling));
        }
    }
    let refused = pairs(include_str!("../testdata/refused.json"));
    assert!(!refused.is_empty());
    for (name, _) in refused {
        assert!(load(&name).is_err() && !valid(&name), "{name} is read");
    }
    assert_eq!(load("CST").unwrap().offset(JULY), -5 * 3600, "CST in July is America/Chicago's");
}

#[test]
fn refuses_names_that_are_not_zones() {
    for name in ["", "Local", "Mars/Base", "../etc/passwd", "Asia/Seoul ", "Etc/Unknown"] {
        assert_eq!(load(name), Err(UnknownZone(name.to_owned())));
    }
}
