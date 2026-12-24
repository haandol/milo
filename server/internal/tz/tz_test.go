package tz

import (
	"bytes"
	"encoding/json"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
	"time"
)

// The embedded database is the pinned toolchain's own, so upgrading Go means copying its zoneinfo.zip here.
func TestEmbedsTheToolchainsZoneDatabase(t *testing.T) {
	toolchain, err := os.ReadFile(filepath.Join(runtime.GOROOT(), "lib", "time", "zoneinfo.zip"))
	if err != nil {
		t.Skip("the toolchain's zone database is not on this host")
	}
	if !bytes.Equal(toolchain, database) {
		t.Fatal("internal/tz/zoneinfo.zip differs from the toolchain's lib/time/zoneinfo.zip; copy it here")
	}
}

// A zone reads the same wherever the server runs: from the embedded database, never the host's.
func TestReadsZonesFromTheEmbeddedDatabaseOnly(t *testing.T) {
	t.Setenv("ZONEINFO", t.TempDir())
	seoul, err := Load("Asia/Seoul")
	if err != nil {
		t.Fatal(err)
	}
	if _, offset := time.Date(2026, 6, 1, 0, 0, 0, 0, seoul).Zone(); offset != 9*3600 {
		t.Fatalf("Asia/Seoul offset = %d", offset)
	}
	if got, err := Load("UTC"); err != nil || got != time.UTC {
		t.Fatalf("UTC = %v, %v", got, err)
	}
	again, _ := Load("Asia/Seoul")
	if again != seoul {
		t.Error("a zone is read once")
	}
}

// Every name ICU takes is read, in any ASCII letter case, as the zone ICU reads for it; the names whose data
// the database does not hold are refused, as is every name ICU refuses.
func TestReadsTheNamesICUTakesAsTheZonesICUReads(t *testing.T) {
	var zones, refused [][2]string
	for file, into := range map[string]*[][2]string{"zones.json": &zones, "testdata/refused.json": &refused} {
		raw, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		if err := json.Unmarshal(raw, into); err != nil {
			t.Fatal(err)
		}
	}
	july := time.Date(2026, 7, 1, 12, 0, 0, 0, time.UTC)
	for _, zone := range zones {
		name, canonical := zone[0], zone[1]
		for _, spelling := range []string{name, strings.ToLower(name), strings.ToUpper(name)} {
			got, err := Load(spelling)
			if err != nil {
				t.Fatalf("%s: %v", spelling, err)
			}
			want, err := Load(canonical)
			if err != nil {
				t.Fatalf("%s reads %s: %v", name, canonical, err)
			}
			_, gotOffset := july.In(got).Zone()
			_, wantOffset := july.In(want).Zone()
			if gotOffset != wantOffset || !Valid(spelling) {
				t.Errorf("%s = %d, want %s's %d", spelling, gotOffset, canonical, wantOffset)
			}
		}
	}
	for _, zone := range refused {
		if _, err := Load(zone[0]); err == nil || Valid(zone[0]) {
			t.Errorf("%s is read", zone[0])
		}
	}
	chicago, _ := Load("CST")
	if _, offset := july.In(chicago).Zone(); offset != -5*3600 {
		t.Errorf("CST in July = %d, want America/Chicago's -18000", offset)
	}
}

func TestRefusesNamesThatAreNotZones(t *testing.T) {
	for _, name := range []string{"", "Local", "Mars/Base", "../etc/passwd", "Asia/Seoul ", "Etc/Unknown"} {
		if _, err := Load(name); err == nil {
			t.Errorf("%q loaded", name)
		}
	}
}
