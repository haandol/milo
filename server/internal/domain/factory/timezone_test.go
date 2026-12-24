package factory_test

import (
	"encoding/json"
	"os"
	"testing"

	"github.com/haandol/milo/server/internal/domain/factory"
)

// testdata/zones.json records what Intl.DateTimeFormat (ICU) answers for every zone name in three letter cases,
// UTC offsets of every shape and names it refuses (testdata/zones.ts).
func TestTimeZonesAreJudgedAsIntlJudgesThem(t *testing.T) {
	data, err := os.ReadFile("testdata/zones.json")
	if err != nil {
		t.Fatal(err)
	}
	var probes []struct {
		Zone  string `json:"zone"`
		Valid bool   `json:"valid"`
	}
	if err := json.Unmarshal(data, &probes); err != nil {
		t.Fatal(err)
	}
	if len(probes) < 2000 {
		t.Fatalf("%d probes", len(probes))
	}
	for _, p := range probes {
		if got := factory.ValidTimeZone(p.Zone); got != p.Valid {
			t.Errorf("%q: %v, Intl %v", p.Zone, got, p.Valid)
		}
	}
}
