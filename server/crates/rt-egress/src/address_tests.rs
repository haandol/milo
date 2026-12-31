use std::net::IpAddr;

use super::{Host, public_address, resolvable_name};

/// The address the proxy connects to for an address a resolver or a client states.
fn public(text: &str) -> Option<String> {
    public_address(text.parse::<IpAddr>().ok()?).map(|address| address.to_string())
}

fn url_host(text: &str) -> Option<String> {
    Host::of_url(text).map(|host| host.to_string())
}

#[test]
fn admits_public_unicast_addresses_only() {
    for address in ["93.184.216.34", "8.8.8.8", "2606:4700:4700::1111", "2a00:1450:4001:80b::200e"] {
        assert_eq!(public(address).as_deref(), Some(address));
    }
    // An IPv4-mapped public address is dialled as IPv4.
    assert_eq!(public("::ffff:8.8.8.8").as_deref(), Some("8.8.8.8"));
    for address in [
        "127.0.0.1",
        "127.1.2.3",
        "0.0.0.0",
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "100.64.0.1",
        "169.254.169.254",
        "169.254.170.2",
        "169.254.169.253",
        "192.0.0.170",
        "192.0.2.1",
        "192.88.99.1",
        "198.18.0.1",
        "198.19.255.255",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "239.255.255.250",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::127.0.0.1",
        "::ffff:127.0.0.1",
        "::ffff:7f00:1",
        "::ffff:10.0.0.1",
        "::ffff:169.254.169.254",
        "64:ff9b::a00:1",
        "100::1",
        "fe80::1",
        "fe80::1%eth0",
        "fc00::1",
        "fd00:ec2::254",
        "fec0::1",
        "ff02::1",
        "2001::1",
        "2001:1ff::1",
        "2001:db8::1",
        "2002:a00:1::1",
        "3fff::1",
        "3fff:fff::1",
        "not-an-address",
    ] {
        assert_eq!(public(address), None, "{address}");
    }
}

#[test]
fn admits_the_neighbours_of_the_refused_ranges() {
    for address in [
        "1.0.0.0",
        "9.255.255.255",
        "11.0.0.0",
        "100.63.255.255",
        "100.128.0.0",
        "126.255.255.255",
        "128.0.0.0",
        "169.253.255.255",
        "169.255.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "192.0.1.0",
        "192.0.3.0",
        "192.88.98.255",
        "192.167.255.255",
        "192.169.0.0",
        "198.17.255.255",
        "198.20.0.0",
        "198.51.101.0",
        "203.0.112.255",
        "223.255.255.255",
        "2001:200::",
        "2001:db7::",
        "2001:db9::",
        "2003::",
        "3fff:1000::",
    ] {
        assert_eq!(public(address).as_deref(), Some(address));
    }
}

#[test]
fn resolves_only_names_no_resolver_reads_as_an_address() {
    let long_label = "a".repeat(64);
    let long_name = ["a".repeat(63).as_str(); 4].join(".");
    for name in ["registry.example", "registry.example.", "localhost", "_dmarc.a-b.example", "1.a", "0xg", "a.0x1z"]
    {
        assert!(resolvable_name(name), "{name}");
    }
    for name in [
        "",
        ".",
        "a..b",
        "a.example..",
        "-a.example",
        "a-.example",
        "a b.example",
        "a%.example",
        "a/b",
        "b\u{fc}cher.example",
        "127.1",
        "127.1.",
        "2130706433",
        "0x7f000001",
        "0X7F000001",
        "a.0x",
        "a.09",
        "::1",
        &long_label,
        &long_name,
    ] {
        assert!(!resolvable_name(name), "{name}");
    }
}

#[test]
fn reads_the_host_of_a_url_as_a_url_parser_does() {
    for (text, host) in [
        ("Registry.Example", "registry.example"),
        ("registry.example.", "registry.example."),
        ("B\u{dc}CHER.example", "xn--bcher-kva.example"),
        ("fa\u{df}.de", "xn--fa-hia.de"),
        ("\u{ff11}\u{ff12}\u{ff17}.0.0.1", "127.0.0.1"),
        ("127.0.0.1", "127.0.0.1"),
        ("127.0.0.1.", "127.0.0.1"),
        ("127.1", "127.0.0.1"),
        ("2130706433", "127.0.0.1"),
        ("0x7F.1", "127.0.0.1"),
        ("0177.0.0.1", "127.0.0.1"),
        ("017700000001", "127.0.0.1"),
        ("0x", "0.0.0.0"),
        ("0", "0.0.0.0"),
        ("4294967295", "255.255.255.255"),
        ("1.16777215", "1.255.255.255"),
        ("a.0xg", "a.0xg"),
        ("[2606:4700:0:0::1111]", "[2606:4700::1111]"),
        ("[2001:db8:0:1:1:1:1:1]", "[2001:db8:0:1:1:1:1:1]"),
        ("[1:0:0:2:0:0:0:3]", "[1:0:0:2::3]"),
        ("[::FFFF:127.0.0.1]", "[::ffff:7f00:1]"),
        ("[::127.0.0.1]", "[::7f00:1]"),
    ] {
        assert_eq!(url_host(text).as_deref(), Some(host), "{text}");
    }
    for text in [
        "",
        "\u{ad}",
        "1.2.3.4.5",
        "1.2.3.256",
        "1.256.3.4",
        "1.2.3.999999999999",
        "256.1",
        "1.16777216",
        "4294967296",
        "99999999999999999999",
        // Past 64 bits the text is a number, whatever follows, so it is never looked up as a name.
        "99999999999999999999x",
        "a.1",
        "1..2",
        "08",
        "0x1.a.2",
        "a\u{200d}b",
        "\u{fffd}",
        "[::1",
        "[]",
        "[1.2.3.4]",
        "[fe80::1%eth0]",
    ] {
        assert_eq!(url_host(text), None, "{text}");
    }
}

#[test]
fn reads_the_host_of_a_tunnel_as_it_is_written() {
    assert_eq!(Host::of_authority("127.0.0.1"), Host::Address([127, 0, 0, 1].into()));
    assert_eq!(Host::of_authority("[::1]"), Host::Address("::1".parse().unwrap()));
    for text in ["127.1", "Registry.Example", "0x7f000001", "[registry.example"] {
        assert_eq!(Host::of_authority(text), Host::Name(text.to_owned()));
    }
}
