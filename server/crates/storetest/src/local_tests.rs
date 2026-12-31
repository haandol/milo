use crate::local::is_loopback;

#[test]
fn only_a_loopback_address_is_a_test_database() {
    for address in ["http://127.0.0.1:8007", "http://localhost:8017/", "http://[::1]:8007"] {
        assert!(is_loopback(address), "{address}");
    }
    for address in [
        "https://dynamodb.us-east-1.amazonaws.com",
        "http://127.0.0.1.example.com:8007",
        "http://127.0.0.1@example.com:8007",
        "http://10.0.0.1:8007",
        "/tmp/socket",
        "http://",
        "",
    ] {
        assert!(!is_loopback(address), "{address}");
    }
}
