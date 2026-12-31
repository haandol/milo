use crate::grants::parse_date;

#[test]
fn a_policys_expiration_is_read_in_the_ecmascript_format_only() {
    for (text, want) in [
        ("2026-12-05", 1_796_428_800_000),
        ("2026-12-05T10:00:00Z", 1_796_464_800_000),
        ("2026-12-05T10:00:00.1234Z", 1_796_464_800_123),
        ("2026-02-30T00:00:00Z", 1_772_409_600_000),
        ("2026-12-05T24:00:00Z", 1_796_515_200_000),
        ("2026", 1_767_225_600_000),
        ("2026-12", 1_796_083_200_000),
        ("+002026-12-05T00:00:00Z", 1_796_428_800_000),
        ("2026-12-05T10:00:00+09:00", 1_796_432_400_000),
        // A time without an offset is UTC wherever the runtime runs.
        ("2026-12-05T10:00", 1_796_464_800_000),
    ] {
        assert_eq!(parse_date(text), Some(want), "{text}");
    }
    for text in [
        "2026-12-05T10Z",
        "2026-13-01",
        "2026-12-05T10:00:60Z",
        "2026-12-05T25:00Z",
        "-000000-01-01",
        "soon",
        // Forms that a browser reads, but no policy has.
        "2026-12-05 10:00:00Z",
        "2026-12-05T10:00:00+0900",
        "Sat, 05 Dec 2026 10:00:00 GMT",
    ] {
        assert_eq!(parse_date(text), None, "{text}");
    }
}
