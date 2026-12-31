//! Which destinations are public, and which one the host of a request denotes.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use idna::AsciiDenyList;
use idna::uts46::{DnsLength, Hyphens, Uts46};

#[cfg(test)]
#[path = "address_tests.rs"]
mod tests;

/// The IPv4 ranges that are not the public internet, by their first address and prefix length: the special-purpose
/// ranges of RFC 6890, which include the link-local services of AWS.
const BLOCKED_IPV4: [(Ipv4Addr, u32); 15] = [
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 0, 2, 0), 24),
    (Ipv4Addr::new(192, 88, 99, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(198, 51, 100, 0), 24),
    (Ipv4Addr::new(203, 0, 113, 0), 24),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(240, 0, 0, 0), 4),
];

/// The address to connect to when `address` is a public unicast destination. An IPv4-mapped IPv6 address is judged and
/// answered as the IPv4 address it is.
pub(crate) fn public_address(address: IpAddr) -> Option<IpAddr> {
    let address = address.to_canonical();
    let public = match address {
        IpAddr::V4(address) => public_ipv4(address),
        IpAddr::V6(address) => public_ipv6(address),
    };
    public.then_some(address)
}

fn public_ipv4(address: Ipv4Addr) -> bool {
    !BLOCKED_IPV4.iter().any(|(first, length)| (address.to_bits() ^ first.to_bits()).leading_zeros() >= *length)
}

/// IPv6 is public only inside 2000::/3 and outside the special-purpose ranges there: the IETF protocol assignments,
/// Teredo among them, the two documentation ranges and 6to4. So loopback, unspecified, IPv4-compatible, NAT64, discard,
/// unique-local, link-local, site-local and multicast addresses are not.
fn public_ipv6(address: Ipv6Addr) -> bool {
    let [first, second, ..] = address.segments();
    let special = match first {
        0x2001 => second < 0x0200 || second == 0x0db8,
        0x2002 => true,
        0x3fff => second < 0x1000,
        _ => false,
    };
    first & 0xe000 == 0x2000 && !special
}

/// Whether the proxy resolves `name`. Forms that a resolver would read as a numeric IPv4 address (`127.1`,
/// `2130706433`, `0x7f000001`) are refused; a real top-level label is never numeric.
pub(crate) fn resolvable_name(name: &str) -> bool {
    let name = name.strip_suffix('.').unwrap_or(name);
    name.len() <= 253 && name.split('.').all(is_dns_label) && !name.rsplit('.').next().is_some_and(is_numeric_label)
}

fn is_dns_label(label: &str) -> bool {
    let known = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    (1..=63).contains(&label.len()) && label.bytes().all(known) && !label.starts_with('-') && !label.ends_with('-')
}

fn is_numeric_label(label: &str) -> bool {
    match strip_hex_prefix(label) {
        Some(digits) => digits.bytes().all(|byte| byte.is_ascii_hexdigit()),
        None => label.bytes().all(|byte| byte.is_ascii_digit()),
    }
}

fn strip_hex_prefix(text: &str) -> Option<&str> {
    text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))
}

/// The host of a request. It is written as a `Host` header names it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Host {
    Address(IpAddr),
    /// A name, which may be one the proxy does not resolve.
    Name(String),
}

impl Host {
    /// Reads the host of a `CONNECT` target.
    pub fn of_authority(text: &str) -> Host {
        let bare = text.strip_prefix('[').and_then(|text| text.strip_suffix(']')).unwrap_or(text);
        bare.parse().map_or_else(|_| Host::Name(bare.to_owned()), Host::Address)
    }

    /// Reads the decoded host of an absolute http URL as a WHATWG URL parser does, so that the destination that is
    /// vetted is the one a client library would connect to: a name in its ASCII form and in lower case, or the IPv4
    /// address it denotes when its last label is a number, in any of the decimal, octal and hexadecimal forms. None for
    /// a host that cannot be read this way.
    pub fn of_url(text: &str) -> Option<Host> {
        if let Some(address) = text.strip_prefix('[') {
            let address: Ipv6Addr = address.strip_suffix(']')?.parse().ok()?;
            return Some(Host::Address(address.into()));
        }
        let name = domain_to_ascii(text).filter(|name| !name.is_empty())?;
        if ends_in_number(&name) {
            return url_ipv4(&name).map(|address| Host::Address(address.into()));
        }
        Some(Host::Name(name))
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Host::Name(name) => f.write_str(name),
            Host::Address(IpAddr::V4(address)) => write!(f, "{address}"),
            // A URL states an IPv4-mapped address in hexadecimal like every other.
            Host::Address(IpAddr::V6(address)) => match address.segments() {
                [0, 0, 0, 0, 0, 0xffff, high, low] => write!(f, "[::ffff:{high:x}:{low:x}]"),
                _ => write!(f, "[{address}]"),
            },
        }
    }
}

/// The "domain to ASCII" step of the WHATWG URL standard: the UTS #46 mapping, nontransitional, with the bidi and joiner
/// rules and without the checks of forbidden characters, hyphens and lengths, which [`resolvable_name`] makes when it
/// decides whether the proxy resolves the name.
fn domain_to_ascii(name: &str) -> Option<String> {
    let ascii = Uts46::new().to_ascii(name.as_bytes(), AsciiDenyList::EMPTY, Hyphens::Allow, DnsLength::Ignore);
    Some(ascii.ok()?.to_ascii_lowercase())
}

/// Whether the last label of a URL's host is a number, which makes the host an IPv4 address or none.
fn ends_in_number(host: &str) -> bool {
    let last = host.strip_suffix('.').unwrap_or(host).rsplit('.').next().unwrap_or_default();
    // `09` is a number here and no valid octal one.
    !last.is_empty() && last.bytes().all(|byte| byte.is_ascii_digit()) || ipv4_number(last).is_some()
}

/// Reads `host` as one to four numbers, of which the last fills the bytes the others leave.
fn url_ipv4(host: &str) -> Option<Ipv4Addr> {
    let host = host.strip_suffix('.').unwrap_or(host);
    let numbers = host.split('.').map(ipv4_number).collect::<Option<Vec<u64>>>()?;
    let (last, first) = numbers.split_last()?;
    if first.len() > 3 || first.iter().any(|number| *number > 0xff) || last >> (8 * (4 - first.len())) > 0 {
        return None;
    }
    let address = first.iter().zip([24, 16, 8]).fold(*last, |address, (number, shift)| address | number << shift);
    u32::try_from(address).ok().map(Ipv4Addr::from_bits)
}

/// One number of an IPv4 address in a URL: decimal, octal after a `0`, or hexadecimal after `0x`.
fn ipv4_number(text: &str) -> Option<u64> {
    let (digits, radix) = match (strip_hex_prefix(text), text.strip_prefix('0')) {
        // `0x` alone is zero.
        (Some(digits), _) => (digits, 16),
        (None, Some(digits)) if !digits.is_empty() => (digits, 8),
        _ if text.is_empty() => return None,
        _ => (text, 10),
    };
    let mut number = 0_u64;
    for digit in digits.chars() {
        let digit = digit.to_digit(radix)?;
        // A number past 64 bits is a number no address holds, whatever follows.
        let Some(longer) = number.checked_mul(radix.into()).and_then(|number| number.checked_add(digit.into()))
        else {
            return Some(u64::MAX);
        };
        number = longer;
    }
    Some(number)
}
