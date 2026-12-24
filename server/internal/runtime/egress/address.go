package egress

import (
	"errors"
	"net/netip"
	"regexp"
	"strconv"
	"strings"

	"golang.org/x/net/idna"
)

// blockedIPv4 are the IPv4 ranges that are not the public internet: the RFC 6890 special-purpose ranges and
// the AWS link-local services.
var blockedIPv4 = []netip.Prefix{
	netip.MustParsePrefix("0.0.0.0/8"),
	netip.MustParsePrefix("10.0.0.0/8"),
	netip.MustParsePrefix("100.64.0.0/10"),
	netip.MustParsePrefix("127.0.0.0/8"),
	netip.MustParsePrefix("169.254.0.0/16"),
	netip.MustParsePrefix("172.16.0.0/12"),
	netip.MustParsePrefix("192.0.0.0/24"),
	netip.MustParsePrefix("192.0.2.0/24"),
	netip.MustParsePrefix("192.88.99.0/24"),
	netip.MustParsePrefix("192.168.0.0/16"),
	netip.MustParsePrefix("198.18.0.0/15"),
	netip.MustParsePrefix("198.51.100.0/24"),
	netip.MustParsePrefix("203.0.113.0/24"),
	netip.MustParsePrefix("224.0.0.0/4"),
	netip.MustParsePrefix("240.0.0.0/4"),
}

func publicIPv4(address netip.Addr) bool {
	for _, prefix := range blockedIPv4 {
		if prefix.Contains(address) {
			return false
		}
	}
	return true
}

// parseIP parses a textual IP address. IPv4 must be dotted decimal without leading zeros; IPv6 may carry a
// zone, which the caller refuses.
func parseIP(text string) (netip.Addr, bool) {
	address, err := netip.ParseAddr(text)
	return address, err == nil
}

// PublicAddress reports the address to connect to when address is a public unicast destination. IPv4-mapped
// IPv6 addresses are judged and returned as IPv4; any other admitted address is returned as given. IPv6 is
// public only inside 2000::/3 and outside the special-purpose ranges there (IETF protocol assignments
// including Teredo, documentation, 6to4 and the 3fff::/20 documentation range), so loopback, unspecified,
// IPv4-compatible, NAT64, discard, unique-local, link-local, site-local and multicast addresses are refused,
// as are zoned addresses and anything that is not an IP address.
func PublicAddress(address string) (string, bool) {
	ip, ok := parseIP(address)
	if !ok {
		return "", false
	}
	if ip.Is4() {
		if publicIPv4(ip) {
			return address, true
		}
		return "", false
	}
	if ip.Zone() != "" {
		return "", false
	}
	if ip.Is4In6() {
		mapped := ip.Unmap()
		if publicIPv4(mapped) {
			return mapped.String(), true
		}
		return "", false
	}
	bytes := ip.As16()
	first := uint16(bytes[0])<<8 | uint16(bytes[1])
	second := uint16(bytes[2])<<8 | uint16(bytes[3])
	switch {
	case first&0xe000 != 0x2000:
		return "", false
	case first == 0x2001 && second < 0x0200:
		return "", false
	case first == 0x2001 && second == 0x0db8:
		return "", false
	case first == 0x2002:
		return "", false
	case first == 0x3fff && second < 0x1000:
		return "", false
	}
	return address, true
}

var (
	dnsLabel     = regexp.MustCompile(`^[A-Za-z0-9_](?:[A-Za-z0-9_-]{0,61}[A-Za-z0-9_])?$`)
	numericLabel = regexp.MustCompile(`(?i)^(?:\d+|0x[0-9a-f]*)$`)
)

// resolvableName reports whether host is a name the proxy resolves itself. Forms that resolvers would read
// as numeric IPv4 (127.1, 2130706433, 0x7f000001) are refused; a real top-level label is never numeric.
func resolvableName(host string) bool {
	name := strings.TrimSuffix(host, ".")
	if name == "" || len(name) > 253 {
		return false
	}
	labels := strings.Split(name, ".")
	for _, label := range labels {
		if !dnsLabel.MatchString(label) {
			return false
		}
	}
	return !numericLabel.MatchString(labels[len(labels)-1])
}

var errInvalidHost = errors.New("invalid URL host")

// domainToASCII is the WHATWG URL "domain to ASCII" step: UTS #46 mapping, nontransitional, with the bidi
// and joiner rules and without the STD3, hyphen and DNS length checks, which the proxy applies afterwards
// when it decides whether a name is one it resolves.
var domainToASCII = idna.New(
	idna.MapForLookup(),
	idna.Transitional(false),
	idna.BidiRule(),
	idna.CheckJoiners(true),
	idna.CheckHyphens(false),
	idna.StrictDomainName(false),
	idna.VerifyDNSLength(false),
)

// urlHostname normalizes the host of an absolute http URL the way a WHATWG URL parser does, so the proxy vets
// the destination a client library would connect to: ASCII letters are lowercased, a host whose last label is
// numeric is read as an IPv4 address in any of its decimal, octal or hexadecimal forms, and bracketed IPv6 is
// serialized canonically; a name is first converted to its ASCII form. A host that cannot be read this way is
// invalid.
func urlHostname(host string) (string, error) {
	if strings.HasPrefix(host, "[") {
		if !strings.HasSuffix(host, "]") {
			return "", errInvalidHost
		}
		ip, err := netip.ParseAddr(host[1 : len(host)-1])
		if err != nil || !ip.Is6() || ip.Zone() != "" {
			return "", errInvalidHost
		}
		return "[" + serializeIPv6(ip) + "]", nil
	}
	if host == "" {
		return "", errInvalidHost
	}
	host, err := domainToASCII.ToASCII(host)
	if err != nil || host == "" {
		return "", errInvalidHost
	}
	host = strings.ToLower(host)
	if !endsInNumber(host) {
		return host, nil
	}
	return parseURLIPv4(host)
}

// endsInNumber reports whether the last label of host is numeric in the WHATWG sense.
func endsInNumber(host string) bool {
	parts := strings.Split(host, ".")
	if parts[len(parts)-1] == "" {
		if len(parts) == 1 {
			return false
		}
		parts = parts[:len(parts)-1]
	}
	last := parts[len(parts)-1]
	if last != "" && strings.Trim(last, "0123456789") == "" {
		return true
	}
	_, ok := urlIPv4Number(last)
	return ok
}

// urlIPv4Number parses one part of a WHATWG IPv4 host: decimal, octal with a leading 0, or hexadecimal with
// a 0x prefix.
func urlIPv4Number(part string) (uint64, bool) {
	if part == "" {
		return 0, false
	}
	base := 10
	switch {
	case len(part) >= 2 && (part[:2] == "0x" || part[:2] == "0X"):
		part, base = part[2:], 16
	case len(part) >= 2 && part[0] == '0':
		part, base = part[1:], 8
	}
	if part == "" {
		return 0, true
	}
	value, err := strconv.ParseUint(part, base, 64)
	if err != nil {
		// Digits outside the base fail; a value too large for 64 bits is out of range either way.
		var numError *strconv.NumError
		if errors.As(err, &numError) && errors.Is(numError.Err, strconv.ErrRange) {
			return 1 << 40, true
		}
		return 0, false
	}
	return value, true
}

func parseURLIPv4(host string) (string, error) {
	parts := strings.Split(host, ".")
	if parts[len(parts)-1] == "" && len(parts) > 1 {
		parts = parts[:len(parts)-1]
	}
	if len(parts) > 4 {
		return "", errInvalidHost
	}
	numbers := make([]uint64, len(parts))
	for i, part := range parts {
		number, ok := urlIPv4Number(part)
		if !ok {
			return "", errInvalidHost
		}
		numbers[i] = number
	}
	for _, number := range numbers[:len(numbers)-1] {
		if number > 255 {
			return "", errInvalidHost
		}
	}
	last := numbers[len(numbers)-1]
	if last >= 1<<(8*(5-len(numbers))) {
		return "", errInvalidHost
	}
	value := last
	for i, number := range numbers[:len(numbers)-1] {
		value += number << (8 * (3 - i))
	}
	return netip.AddrFrom4([4]byte{byte(value >> 24), byte(value >> 16), byte(value >> 8), byte(value)}).String(), nil
}

// serializeIPv6 writes ip as lowercase hexadecimal groups with the first longest run of two or more zero
// groups compressed, without an embedded IPv4 form.
func serializeIPv6(ip netip.Addr) string {
	bytes := ip.As16()
	var groups [8]uint16
	for i := range groups {
		groups[i] = uint16(bytes[2*i])<<8 | uint16(bytes[2*i+1])
	}
	start, length := -1, 1
	for i := 0; i < 8; {
		if groups[i] != 0 {
			i++
			continue
		}
		j := i
		for j < 8 && groups[j] == 0 {
			j++
		}
		if j-i > length {
			start, length = i, j-i
		}
		i = j
	}
	var text strings.Builder
	for i := 0; i < 8; i++ {
		if i == start {
			text.WriteString("::")
			i += length - 1
			continue
		}
		if text.Len() > 0 && !strings.HasSuffix(text.String(), ":") {
			text.WriteByte(':')
		}
		text.WriteString(strconv.FormatUint(uint64(groups[i]), 16))
	}
	return text.String()
}
