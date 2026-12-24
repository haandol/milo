package sourceproviders

import (
	"encoding/json"
	"os"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
)

// recorded is what the TypeScript source provider rules answered: testdata/providers.json, the recorded
// TypeScript behavior.
type recorded struct {
	ActiveProviders []cstore.Provider `json:"activeProviders"`
	CommitFiles     int               `json:"commitFiles"`
	CommitFileBytes int               `json:"commitFileBytes"`
	Providers       []struct {
		Provider cstore.Provider `json:"provider"`
		Active   bool            `json:"active"`
		Labels   bool            `json:"labels"`
		Limits   *struct {
			CommitFiles int `json:"commitFiles"`
		} `json:"limits"`
	} `json:"providers"`
	Origins     []match `json:"origins"`
	Roles       []match `json:"roles"`
	ExternalIDs []match `json:"externalIds"`
}

type match struct {
	Text    string `json:"text"`
	Matches bool   `json:"matches"`
}

func fixture(t *testing.T) recorded {
	t.Helper()
	raw, err := os.ReadFile("testdata/providers.json")
	if err != nil {
		t.Fatal(err)
	}
	var out recorded
	if err := json.Unmarshal(raw, &out); err != nil {
		t.Fatal(err)
	}
	return out
}

// The active providers, labels and commit limits of each provider are the TypeScript server's.
func TestProviderRules(t *testing.T) {
	f := fixture(t)
	if len(f.ActiveProviders) != len(ActiveProviders) {
		t.Fatalf("active providers %v, want %v", ActiveProviders, f.ActiveProviders)
	}
	for i, provider := range f.ActiveProviders {
		if ActiveProviders[i] != provider {
			t.Fatalf("active providers %v, want %v", ActiveProviders, f.ActiveProviders)
		}
	}
	if CodeCommitCommitFiles != f.CommitFiles || CodeCommitCommitFileBytes != f.CommitFileBytes {
		t.Fatalf("commit limits %d files and %d bytes, want %d and %d", CodeCommitCommitFiles, CodeCommitCommitFileBytes,
			f.CommitFiles, f.CommitFileBytes)
	}
	for _, item := range f.Providers {
		if got := Active(item.Provider); got != item.Active {
			t.Errorf("Active(%s) = %v", item.Provider, got)
		}
		if got := SupportsLabels(item.Provider); got != item.Labels {
			t.Errorf("SupportsLabels(%s) = %v", item.Provider, got)
		}
		got := CommitLimits(item.Provider)
		if (got == nil) != (item.Limits == nil) || (got != nil && got.CommitFiles != item.Limits.CommitFiles) {
			t.Errorf("CommitLimits(%s) = %v, want %v", item.Provider, got, item.Limits)
		}
	}
}

// The origin, role and external ID shapes accept and refuse what the TypeScript patterns do.
func TestShapes(t *testing.T) {
	f := fixture(t)
	for _, c := range []struct {
		name    string
		pattern interface{ MatchString(string) bool }
		cases   []match
	}{{"origin", CodeCommitOrigin, f.Origins}, {"role", RoleARN, f.Roles}, {"external ID", ExternalID, f.ExternalIDs}} {
		for _, item := range c.cases {
			if got := c.pattern.MatchString(item.Text); got != item.Matches {
				t.Errorf("%s %q matches = %v, want %v", c.name, item.Text, got, item.Matches)
			}
		}
	}
}
