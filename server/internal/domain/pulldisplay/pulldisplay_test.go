package pulldisplay

import (
	"encoding/json"
	"os"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/jsjson"
)

// recorded is what the TypeScript pull display rules answered: testdata/pulls.json, the recorded TypeScript
// behavior.
type recorded struct {
	Heads []struct {
		Name        string          `json:"name"`
		Pull        json.RawMessage `json:"pull"`
		CIRepair    json.RawMessage `json:"ciRepair"`
		Landing     json.RawMessage `json:"landing"`
		ReadingBack struct {
			CIRepair bool `json:"ciRepair"`
			Landing  bool `json:"landing"`
		} `json:"readingBack"`
	} `json:"heads"`
	Merges []struct {
		Name        string          `json:"name"`
		Pull        json.RawMessage `json:"pull"`
		PersonMerge *string         `json:"personMerge"`
	} `json:"merges"`
}

func fixture(t *testing.T) recorded {
	t.Helper()
	raw, err := os.ReadFile("testdata/pulls.json")
	if err != nil {
		t.Fatal(err)
	}
	var out recorded
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

func decodePull(t *testing.T, raw json.RawMessage) *cstore.PullsClass {
	t.Helper()
	var pull cstore.PullsClass
	if err := json.Unmarshal(raw, &pull); err != nil {
		t.Fatal(err)
	}
	return &pull
}

// canonical is raw as JSON.stringify writes it.
func canonical(t *testing.T, raw json.RawMessage) string {
	t.Helper()
	value, err := jsjson.ParseBytes(raw)
	if err != nil {
		t.Fatal(err)
	}
	return string(jsjson.MustStringify(value))
}

func encoded(t *testing.T, record *cstore.PullCiRepair) string {
	t.Helper()
	if record == nil {
		return "null"
	}
	out, err := json.Marshal(record)
	if err != nil {
		t.Fatal(err)
	}
	return string(out)
}

// A head record is the current head's only, and reads back only while its outcome is unknown.
func TestHeadRecordAndReadingBack(t *testing.T) {
	for _, item := range fixture(t).Heads {
		t.Run(item.Name, func(t *testing.T) {
			pull := decodePull(t, item.Pull)
			ciRepair, landing := HeadRecord(pull, CIRepair), HeadRecord(pull, Landing)
			if got, want := encoded(t, ciRepair), canonical(t, item.CIRepair); got != want {
				t.Errorf("ciRepair = %s, want %s", got, want)
			}
			if got, want := encoded(t, landing), canonical(t, item.Landing); got != want {
				t.Errorf("landing = %s, want %s", got, want)
			}
			if got := ReadingBack(ciRepair); got != item.ReadingBack.CIRepair {
				t.Errorf("ciRepair reading back = %v", got)
			}
			if got := ReadingBack(landing); got != item.ReadingBack.Landing {
				t.Errorf("landing reading back = %v", got)
			}
		})
	}
}

// A person's merge reads against the tier's qualified approvals; Milo's or an unattributed one reads as none.
func TestPersonMerge(t *testing.T) {
	for _, item := range fixture(t).Merges {
		t.Run(item.Name, func(t *testing.T) {
			want := ""
			if item.PersonMerge != nil {
				want = *item.PersonMerge
			}
			if got := PersonMerge(decodePull(t, item.Pull)); got != want {
				t.Fatalf("got %q, want %q", got, want)
			}
		})
	}
}
