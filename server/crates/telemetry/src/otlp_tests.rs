use crate::otlp::nanos;

#[test]
fn a_time_is_rounded_to_the_millisecond_with_halves_up() {
    for (ms, want) in [
        (0.0, "0"),
        (1.5, "2000000"),
        (2.5, "3000000"),
        (-0.5, "0"),
        (-1.5, "-1000000"),
        (0.49999999999999994, "0"),
        (1_700_000_000_000.0, "1700000000000000000"),
        (1_700_000_000_000.5, "1700000000001000000"),
        (f64::NAN, "0"),
        (f64::INFINITY, "0"),
    ] {
        assert_eq!(nanos(ms), want, "{ms}");
    }
}
