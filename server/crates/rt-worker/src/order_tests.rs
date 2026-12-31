use std::time::Duration;

use crate::order::{Order, is_loopback_gateway};

#[test]
fn a_line_outside_the_protocol_is_no_order() {
    for line in [
        "",
        "not json",
        "[1]",
        r#""cancel""#,
        "null",
        "{}",
        r#"{"type":7}"#,
        r#"{"type":"boot"}"#,
        // Node keeps its own channel's messages from its program; they never cancel.
        r#"{"cmd":"NODE_HANDLE","type":"cancel"}"#,
        r#"{"type":"stall"}"#,
        r#"{"type":"stall","quietMs":"0"}"#,
        r#"{"type":"run"}"#,
        r#"{"type":"run","baseUrl":1}"#,
    ] {
        assert_eq!(Order::read(line.as_bytes()), None, "{line}");
    }
    assert_eq!(Order::read(br#"{"cmd":"NODE_","type":"cancel"}"#), Some(Order::Cancel));
}

#[test]
fn a_stall_order_states_any_number_of_milliseconds() {
    for (stated, quiet) in [
        ("0", Duration::ZERO),
        ("-1", Duration::ZERO),
        ("0.5", Duration::from_micros(500)),
        ("60000", Duration::from_secs(60)),
        ("1e300", Duration::MAX),
    ] {
        let line = format!(r#"{{"type":"stall","quietMs":{stated}}}"#);
        assert_eq!(Order::read(line.as_bytes()), Some(Order::Stall { quiet }), "{stated}");
    }
}

#[test]
fn only_a_plain_loopback_gateway_at_its_v1_route_is_accepted() {
    for accepted in [
        "http://127.0.0.1:43123/v1",
        "HTTP://127.0.0.1:43123/v1",
        "http://127.0.0.1/v1",
        "http://127.0.0.1:43123/v1?x=1#y",
        "http://:@127.0.0.1:43123/v1",
    ] {
        assert!(is_loopback_gateway(accepted), "{accepted}");
    }
    for refused in [
        "https://127.0.0.1:43123/v1",
        "http://localhost:43123/v1",
        "http://127.0.0.2:43123/v1",
        "http://[::1]:43123/v1",
        "http://[127.0.0.1]:43123/v1",
        "http://user@127.0.0.1:43123/v1",
        "http://:secret@127.0.0.1/v1",
        "http://127.0.0.1:43123/v1/",
        "http://127.0.0.1:43123/",
        "http://127.0.0.1:43123/v2",
        "http://127.0.0.1:43123/%761",
        "http://127.0.0.1:99999/v1",
        "http://127.0.0.1:43123/v1 x",
        "127.0.0.1:43123/v1",
        "http:127.0.0.1/v1",
        "",
    ] {
        assert!(!is_loopback_gateway(refused), "{refused}");
    }
}
