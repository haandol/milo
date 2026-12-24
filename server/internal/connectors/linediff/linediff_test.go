package linediff

import (
	"encoding/json"
	"os"
	"testing"
)

type fixture struct {
	Name   string `json:"name"`
	Before string `json:"before"`
	After  string `json:"after"`
	Patch  *struct {
		Additions int    `json:"additions"`
		Deletions int    `json:"deletions"`
		Patch     string `json:"patch"`
	} `json:"patch"`
}

// The patches, counts and the bounded work limit are the TypeScript's, byte for byte: testdata/patches.json is
// the recorded TypeScript behavior.
func TestComputesTheTypeScriptUnifiedPatch(t *testing.T) {
	data, err := os.ReadFile("testdata/patches.json")
	if err != nil {
		t.Fatal(err)
	}
	var cases []fixture
	if err := json.Unmarshal(data, &cases); err != nil {
		t.Fatal(err)
	}
	for _, c := range cases {
		t.Run(c.Name, func(t *testing.T) {
			got := UnifiedPatch(c.Before, c.After)
			if c.Patch == nil {
				if got != nil {
					t.Fatalf("want no patch past the work limit, got %+v", got)
				}
				return
			}
			if got == nil || got.Additions != c.Patch.Additions || got.Deletions != c.Patch.Deletions || got.Patch != c.Patch.Patch {
				t.Fatalf("got %+v\nwant %+v", got, *c.Patch)
			}
		})
	}
}
