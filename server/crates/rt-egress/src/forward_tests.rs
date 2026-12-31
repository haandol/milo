use super::{Destination, remove_dot_segments};

/// The host header, port and path of the request that is sent for `target`.
fn destination(target: &str) -> Option<(String, u16, String)> {
    let destination = Destination::parse(target)?;
    Some((destination.authority(), destination.port, destination.path))
}

#[test]
fn reads_where_an_absolute_http_uri_leads() {
    for (target, authority, port, path) in [
        ("http://registry.example", "registry.example", 80, "/"),
        ("HTTP://Registry.Example:80/a?b?c#d", "registry.example", 80, "/a?b?c"),
        ("http://registry.example:/", "registry.example", 80, "/"),
        ("http://registry.example:0008080/%2F", "registry.example:8080", 8080, "/%2F"),
        ("http://@registry.example/a//b/", "registry.example", 80, "/a//b/"),
        ("http://:@registry.example?q", "registry.example", 80, "/?q"),
        ("http://[2606:4700:0::1111]/", "[2606:4700::1111]", 80, "/"),
        ("http://[2606:4700::1111]:8080/", "[2606:4700::1111]:8080", 8080, "/"),
        ("http://0x5db8d822/", "93.184.216.34", 80, "/"),
    ] {
        assert_eq!(destination(target), Some((authority.to_owned(), port, path.to_owned())), "{target}");
    }
}

#[test]
fn refuses_a_uri_it_cannot_vet_or_would_have_to_originate() {
    for target in [
        "https://registry.example/",
        "ftp://registry.example/",
        "http://user@registry.example/",
        "http://:password@registry.example/",
        "http:registry.example",
        "http:/registry.example",
        "http:///path",
        "//registry.example/",
        "/path",
        "registry.example/",
        "http://registry.example:0/",
        "http://registry.example:65536/",
        "http://registry.example:99999999999999999999/",
        "http://registry.example:x/",
        "http://[fe80::1%25eth0]/",
        "http://[::1/",
        "http://1.2.3.256/",
        "http://a%20b/",
        "http://%ff/",
    ] {
        assert_eq!(destination(target), None, "{target}");
    }
}

#[test]
fn resolves_dot_segments_as_a_url_parser_does() {
    for (path, resolved) in [
        ("", "/"),
        ("/", "/"),
        ("/a/./b/../c", "/a/c"),
        ("/a/b/..", "/a/"),
        ("/a/.", "/a/"),
        ("/..", "/"),
        ("/../../a", "/a"),
        ("/%2e%2E/a/%2e/b/.%2e/c", "/a/c"),
        ("/a//../b", "/a/b"),
        ("/.../.a", "/.../.a"),
        ("//..", "/"),
    ] {
        assert_eq!(remove_dot_segments(path), resolved, "{path}");
    }
}
