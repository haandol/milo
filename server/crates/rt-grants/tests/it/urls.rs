use rt_grants::urls::{has_credentials, is_loopback_url, origin, parse_absolute};

#[test]
fn an_absolute_url_names_a_scheme_and_a_host() {
    for text in
        ["", "/path", "//host/path", "https:", "https:///path", "mailto:someone@example.com", "%zz", "a b://c"]
    {
        assert!(parse_absolute(text).is_none(), "{text}");
    }
}

#[test]
fn an_origin_is_written_as_a_browser_writes_it() {
    for (text, want) in [
        ("HTTPS://Example.COM/Path?query", "https://example.com"),
        ("https://example.com:443/", "https://example.com"),
        ("http://example.com:80", "http://example.com"),
        ("https://example.com:80", "https://example.com:80"),
        ("http://127.0.0.1:9000/bucket", "http://127.0.0.1:9000"),
        ("http://[::1]:9000", "http://[::1]:9000"),
        ("http://[FE80::1]/", "http://[fe80::1]"),
    ] {
        assert_eq!(origin(&parse_absolute(text).unwrap()), want, "{text}");
    }
}

#[test]
fn only_the_literal_loopback_addresses_over_plain_http_are_local() {
    for (text, want) in [
        ("http://127.0.0.1", true),
        ("HTTP://127.0.0.1:8080/x", true),
        ("http://[::1]:8080/", true),
        ("https://127.0.0.1/", false),
        ("http://127.1/", false),
        ("http://0x7f000001/", false),
        ("http://127.0.0.2/", false),
        ("http://localhost/", false),
        ("http://127.0.0.1.attacker.example/", false),
        ("http://[::ffff:127.0.0.1]/", false),
    ] {
        assert_eq!(is_loopback_url(&parse_absolute(text).unwrap()), want, "{text}");
    }
}

#[test]
fn a_user_or_a_password_is_a_credential() {
    for (text, want) in [
        ("https://host/", false),
        ("https://@host/", false),
        ("https://user@host/", true),
        ("https://:password@host/", true),
        ("https://:@host/", true),
    ] {
        assert_eq!(has_credentials(&parse_absolute(text).unwrap()), want, "{text}");
    }
}
