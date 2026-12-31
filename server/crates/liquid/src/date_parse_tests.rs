use super::parse;

fn time(text: &str) -> f64 {
    parse(text.as_ref())
}

const MIDNIGHT: f64 = 1_795_046_400_000.0; // 2026-11-19T00:00:00Z
const HOUR: f64 = 3_600_000.0;

#[test]
fn a_date_and_time_in_the_iso_format_is_read_in_its_zone() {
    for (text, expected) in [
        ("2026-11-19", MIDNIGHT),
        ("2026-11-19T00:00:00Z", MIDNIGHT),
        ("2026-11-19T10:20", MIDNIGHT + 10.0 * HOUR + 1_200_000.0),
        ("2026-11-19T10:00:00.123456Z", MIDNIGHT + 10.0 * HOUR + 123.0),
        ("2026-11-19T00:00:00+09:00", MIDNIGHT - 9.0 * HOUR),
        ("2026-11-19T00:00:00-0530", MIDNIGHT + 5.5 * HOUR),
        ("2026-11-18T24:00:00Z", MIDNIGHT),
        ("+275760-09-13T00:00:00Z", 8.64e15),
        ("1970", 0.0),
    ] {
        assert_eq!(time(text), expected, "{text}");
    }
}

#[test]
fn the_forms_people_write_are_read_as_v8_reads_them() {
    for text in [
        "Nov 19, 2026",
        "19 November 2026",
        "november-19-2026",
        "Thu Nov 19 2026",
        "11/19/2026",
        "2026/11/19",
        "11/19/26",
        "2026-11-19 12:00 AM",
        "2026-11-19 09:00 GMT+0900",
        "Nov 18 2026 7:00 PM EST",
        "Nov (the (first) month) 19 2026",
    ] {
        assert_eq!(time(text), MIDNIGHT, "{text}");
    }
    // A day the month does not have is one of the next.
    assert_eq!(time("Feb 30 2026"), time("2026-03-02"));
}

#[test]
fn what_states_no_time_is_not_a_number() {
    for text in [
        "",
        "abc",
        "Nov",
        "2026-13-01",
        "2026-11-19T",
        "2026-11-19T25:00",
        "2026-11-19T10:60",
        "2026-11-18T24:00:01Z",
        "2026-11-19T10:20:30 extra",
        "-000000-01-01T00:00:00Z",
        "+275760-09-13T00:00:01Z",
        "13:00 PM Nov 19 2026",
        "1 2 3 4",
        "999999999-1-1",
    ] {
        assert!(time(text).is_nan(), "{text}");
    }
}

/// V8 keeps a zone's offset in an integer of 31 bits.
#[test]
fn a_zone_is_read_as_far_as_v8_has_room_for_it() {
    let hours = 298_261.0;
    assert_eq!(time("2026-11-19 00:00 -298261:00"), MIDNIGHT + hours * HOUR);
    assert_eq!(time("2026-11-19 00:00 +298261:00"), MIDNIGHT - hours * HOUR);
    for text in ["2026-11-19 00:00 -298262:00", "2026-11-19 00:00 +298262:00", "2026-11-19 00:00 +999999999:00"] {
        assert!(time(text).is_nan(), "{text}");
    }
}
