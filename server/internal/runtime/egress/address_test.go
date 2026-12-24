package egress

import "testing"

func TestAdmitsPublicUnicastAddressesOnly(t *testing.T) {
	for _, address := range []string{"93.184.216.34", "8.8.8.8", "2606:4700:4700::1111", "2a00:1450:4001:80b::200e"} {
		if got, ok := PublicAddress(address); !ok || got != address {
			t.Errorf("PublicAddress(%q) = %q, %v; want %q, true", address, got, ok, address)
		}
	}
	// An IPv4-mapped public address is dialled as IPv4.
	if got, ok := PublicAddress("::ffff:8.8.8.8"); !ok || got != "8.8.8.8" {
		t.Errorf("PublicAddress(::ffff:8.8.8.8) = %q, %v; want 8.8.8.8, true", got, ok)
	}
	for _, address := range []string{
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
		"198.18.0.1",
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
		"2001:db8::1",
		"2002:a00:1::1",
		"3fff::1",
		"not-an-address",
	} {
		if got, ok := PublicAddress(address); ok || got != "" {
			t.Errorf("PublicAddress(%q) = %q, %v; want refused", address, got, ok)
		}
	}
}
