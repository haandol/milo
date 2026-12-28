package reviewdomain

import (
	"encoding/json"
	"errors"
	"slices"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/connectors/source"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

type record struct {
	Cases    []string `json:"cases"`
	Contents []string `json:"contents"`
}

func (r record) under() UnderTierRecord { return UnderTierRecord{Cases: r.Cases, Contents: r.Contents} }

type rulesFixture struct {
	RubricContents []struct {
		Name    string          `json:"name"`
		Rubric  json.RawMessage `json:"rubric"`
		Content string          `json:"content"`
	} `json:"rubricContents"`
	Activation []struct {
		Name     string          `json:"name"`
		Policy   json.RawMessage `json:"policy"`
		Record   record          `json:"record"`
		Problems []string        `json:"problems"`
	} `json:"activation"`
	Revalidations []struct {
		Name       string          `json:"name"`
		Policy     json.RawMessage `json:"policy"`
		ExampleIDs []string        `json:"exampleIds"`
		Record     record          `json:"record"`
		Code       *domain.Code    `json:"code"`
	} `json:"revalidations"`
	Derived []struct {
		Name       string                `json:"name"`
		Examples   []cstore.Example      `json:"examples"`
		Ontology   bool                  `json:"ontology"`
		Boundaries map[string]Boundaries `json:"boundaries"`
		Rubric     json.RawMessage       `json:"rubric"`
		Rationale  string                `json:"rationale"`
		Failed     bool                  `json:"failed"`
	} `json:"derived"`
	Capabilities []struct {
		Capabilities cstore.Capabilities `json:"capabilities"`
		Reason       *string             `json:"reason"`
	} `json:"capabilities"`
	Shown []struct {
		State struct {
			Requested []string `json:"requested"`
			Reviews   []struct {
				Identity string `json:"identity"`
			} `json:"reviews"`
			Rule *struct {
				Required int      `json:"required"`
				Members  []string `json:"members"`
			} `json:"rule"`
		} `json:"state"`
		Codecommit bool     `json:"codecommit"`
		Required   int      `json:"required"`
		Identities []string `json:"identities"`
		Shown      bool     `json:"shown"`
	} `json:"shown"`
	Unvoids []struct {
		Pull  cstore.PullsClass `json:"pull"`
		Basis struct {
			Tier        cstore.PullTierLabel `json:"tier"`
			Fingerprint string               `json:"fingerprint"`
			At          *float64             `json:"at"`
		} `json:"basis"`
		Clears bool `json:"clears"`
	} `json:"unvoids"`
	Holds []struct {
		Pull  cstore.PullsClass `json:"pull"`
		Holds bool              `json:"holds"`
	} `json:"holds"`
	Heads []struct {
		Pull  cstore.PullsClass `json:"pull"`
		Heads []string          `json:"heads"`
	} `json:"heads"`
	SameSets []struct {
		Left  []string `json:"left"`
		Right []string `json:"right"`
		Same  bool     `json:"same"`
	} `json:"sameSets"`
	Again []struct {
		Key   string `json:"key"`
		Again bool   `json:"again"`
	} `json:"again"`
	UntieredDigests []string `json:"untieredDigests"`
	NoticeOnly      struct {
		With    []string `json:"with"`
		Without []string `json:"without"`
	} `json:"noticeOnly"`
	Comments []struct {
		Name      string                  `json:"name"`
		Judgment  cstore.PullTierJudgment `json:"judgment"`
		Approvals *struct {
			Required float64  `json:"required"`
			Approved *float64 `json:"approved"`
		} `json:"approvals"`
		Notice *string `json:"notice"`
		Body   string  `json:"body"`
	} `json:"comments"`
	Untiered []struct {
		Notice *string `json:"notice"`
		Body   string  `json:"body"`
	} `json:"untiered"`
	Invalidated []struct {
		Reason string  `json:"reason"`
		Notice *string `json:"notice"`
		Body   string  `json:"body"`
	} `json:"invalidated"`
}

func ruleCases(t *testing.T) rulesFixture {
	var f rulesFixture
	fixture(t, "rules.json", &f)
	return f
}

// The rubric content is the TypeScript's digest, the same for any order of keys and lists.
func TestRubricContentAsTypeScript(t *testing.T) {
	f := ruleCases(t)
	contents := map[string]string{}
	for _, item := range f.RubricContents {
		got := RubricContent(item.Rubric)
		if got != item.Content {
			t.Errorf("%s: content %s, want %s", item.Name, got, item.Content)
		}
		contents[item.Name] = got
	}
	if contents["rubric"] != contents["reordered rubric"] || contents["lanes in one order"] != contents["lanes in another order"] {
		t.Error("reordering a rubric changed its content")
	}
	if RubricContent(nil) != contents["null"] {
		t.Error("no rubric has another content than null")
	}
}

// tests/review-rubric-validation.test.ts, tests/review-rubric-under-tier.test.ts and tests/automation.test.ts:
// the reasons a revision cannot be activated, exactly as a management screen shows them.
func TestActivationProblemsAsTypeScript(t *testing.T) {
	for _, item := range ruleCases(t).Activation {
		t.Run(item.Name, func(t *testing.T) {
			got := ActivationProblems(item.Policy, item.Record.under())
			if !slices.Equal(got, item.Problems) {
				t.Errorf("problems %q, want %q", got, item.Problems)
			}
		})
	}
}

// A revision that recorded an under-tier, or has the content of one that did, is not validated again
// (conflict), and a validation must include every unknown and under-tier case (invalid input).
func TestRevalidationRefusesAsTypeScript(t *testing.T) {
	for _, item := range ruleCases(t).Revalidations {
		t.Run(item.Name, func(t *testing.T) {
			err := Revalidation(item.Policy, item.ExampleIDs, item.Record.under())
			var failure *domain.Error
			switch {
			case item.Code == nil && err != nil:
				t.Errorf("refused with %v", err)
			case item.Code != nil && (!errors.As(err, &failure) || failure.Code != *item.Code):
				t.Errorf("error %v, want %s", err, *item.Code)
			}
		})
	}
}

// The drafted rubric and its rationale, as the TypeScript drafts them from the same examples.
func TestDeriveRubricAsTypeScript(t *testing.T) {
	for _, item := range ruleCases(t).Derived {
		t.Run(item.Name, func(t *testing.T) {
			rubric, rationale, err := DeriveRubric(item.Examples, item.Ontology, func(example *cstore.Example) Boundaries {
				return item.Boundaries[example.ID]
			})
			if (err != nil) != item.Failed {
				t.Fatalf("error %v, want failure %v", err, item.Failed)
			}
			if item.Failed {
				return
			}
			// A change type cut inside a surrogate pair keeps its lone surrogate, which only jsjson reads back.
			var expected cstore.TierRubric
			if err := json.Unmarshal(item.Rubric, &expected); err != nil {
				t.Fatal(err)
			}
			for i := range rubric.FastLanes {
				want, _ := member(tree(item.Rubric), "fastLanes").([]any)[i].(*jsjson.Object).String("changeType")
				if rubric.FastLanes[i].ChangeType != want {
					t.Errorf("change type %q, want %q", rubric.FastLanes[i].ChangeType, want)
				}
				rubric.FastLanes[i].ChangeType, expected.FastLanes[i].ChangeType = "", ""
			}
			got, _ := json.Marshal(rubric)
			want, _ := json.Marshal(expected)
			if string(got) != string(want) {
				t.Errorf("rubric\n%s\nwant\n%s", got, want)
			}
			if rationale != item.Rationale {
				t.Errorf("rationale\n%s\nwant\n%s", rationale, item.Rationale)
			}
		})
	}
}

func TestApplyUnconfirmedAsTypeScript(t *testing.T) {
	for _, item := range ruleCases(t).Capabilities {
		want := ""
		if item.Reason != nil {
			want = *item.Reason
		}
		if got := ApplyUnconfirmed(&item.Capabilities); got != want {
			t.Errorf("reason %q, want %q", got, want)
		}
	}
}

func TestRequestShownAsTypeScript(t *testing.T) {
	for i, item := range ruleCases(t).Shown {
		state := source.PullReviewState{Requested: item.State.Requested}
		for _, review := range item.State.Reviews {
			state.Reviews = append(state.Reviews, source.PullReview{Identity: review.Identity})
		}
		if rule := item.State.Rule; rule != nil {
			state.Rule = &source.ApprovalRule{Required: rule.Required, Members: rule.Members}
		}
		if got := RequestShown(&state, item.Codecommit, item.Required, item.Identities); got != item.Shown {
			t.Errorf("case %d: shown %v, want %v", i, got, item.Shown)
		}
	}
}

func TestUnvoidedAsTypeScript(t *testing.T) {
	for i, item := range ruleCases(t).Unvoids {
		basis := RuleBasis{Tier: item.Basis.Tier, Fingerprint: item.Basis.Fingerprint, At: item.Basis.At}
		if got := Unvoided(&item.Pull, basis); got != item.Clears {
			t.Errorf("case %d: clears %v, want %v", i, got, item.Clears)
		}
	}
}

func TestPullRecordRulesAsTypeScript(t *testing.T) {
	f := ruleCases(t)
	for i, item := range f.Holds {
		if got := HoldsTierWrites(&item.Pull); got != item.Holds {
			t.Errorf("holds case %d: %v, want %v", i, got, item.Holds)
		}
	}
	for i, item := range f.Heads {
		if got := MiloHeads(&item.Pull); !slices.Equal(got, item.Heads) {
			t.Errorf("heads case %d: %q, want %q", i, got, item.Heads)
		}
	}
	for _, item := range f.SameSets {
		if got := SameSet(item.Left, item.Right); got != item.Same {
			t.Errorf("SameSet(%q, %q) = %v", item.Left, item.Right, got)
		}
	}
	for _, item := range f.Again {
		if got := Again(item.Key); got != item.Again {
			t.Errorf("Again(%q) = %v", item.Key, got)
		}
	}
}

// The tier comments people read on the provider are the TypeScript's, byte for byte, and so are the digests
// of the comments that show no tier.
func TestTierCommentsAsTypeScript(t *testing.T) {
	f := ruleCases(t)
	for _, item := range f.Comments {
		t.Run(item.Name, func(t *testing.T) {
			var approvals *Approvals
			if item.Approvals != nil {
				approvals = &Approvals{Required: item.Approvals.Required, Approved: item.Approvals.Approved}
			}
			if got := TierCommentBody(&item.Judgment, approvals, item.Notice); got != item.Body {
				t.Errorf("body\n%s\nwant\n%s", got, item.Body)
			}
		})
	}
	for _, item := range f.Untiered {
		if got := UntieredCommentBody(item.Notice); got != item.Body {
			t.Errorf("untiered body\n%s\nwant\n%s", got, item.Body)
		}
	}
	for _, item := range f.Invalidated {
		if got := InvalidatedCommentBody(item.Reason, item.Notice); got != item.Body {
			t.Errorf("invalidated body\n%s\nwant\n%s", got, item.Body)
		}
	}
	if !slices.Equal(Untiered, f.UntieredDigests) || !slices.Equal(NoticeOnly.With, f.NoticeOnly.With) ||
		!slices.Equal(NoticeOnly.Without, f.NoticeOnly.Without) {
		t.Error("the digests of the comments that show no tier differ from the TypeScript's")
	}
}

// Untrusted text in a comment opens no HTML, mentions nobody and fakes no heading, on one bounded line.
func TestCommentTextIsPlain(t *testing.T) {
	line := plain("  a\n<b>  @c `#` " + strings.Repeat("é", 400))
	if strings.ContainsAny(line, "<>\n") || !strings.Contains(line, "@​c") || !strings.Contains(line, "\\`\\#\\`") {
		t.Errorf("plain line %q", line)
	}
	if n := jsjson.Length(line); n != maxLine || !strings.HasSuffix(line, "…") {
		t.Errorf("plain line of %d units", n)
	}
}

// A judgment that fixed the project's verification strength shows it under the verification perspective, with
// what is missing; the rest of the comment is the same as without it.
func TestTheTierCommentShowsTheVerificationStrengthUnderItsPerspective(t *testing.T) {
	f := ruleCases(t)
	if len(f.Comments) == 0 {
		t.Fatal("no recorded comments")
	}
	item := f.Comments[0]
	judgment := item.Judgment
	plain := TierCommentBody(&judgment, nil, nil)
	judgment.VerificationStrength = &cstore.VerificationStrength{Kinds: []cstore.CheckKind{cstore.Other},
		Missing: []cstore.VerificationGap{cstore.Static, cstore.VerificationGapTest}}
	weak := TierCommentBody(&judgment, nil, nil)
	line := "  - 검증 강도 부족: 등록 검사에 정적 검사(type 또는 lint)와 테스트(test)가 없습니다 (선언된 종류 other). " +
		"이 표시는 등급을 바꾸지 않습니다."
	lines := strings.Split(weak, "\n")
	at := slices.Index(lines, line)
	if at < 1 || !strings.HasPrefix(lines[at-1], "- 검증 근거: ") {
		t.Fatalf("no strength line under the verification perspective:\n%s", weak)
	}
	if strings.Join(slices.Delete(lines, at, at+1), "\n") != plain {
		t.Errorf("the strength changed the rest of the comment:\n%s", weak)
	}
	// A strength fixed with whether any check declares a kind says what the gap does to the tier.
	undeclared, declared := false, true
	judgment.VerificationStrength = &cstore.VerificationStrength{Kinds: []cstore.CheckKind{cstore.Other},
		Missing: []cstore.VerificationGap{cstore.Static, cstore.VerificationGapTest}, Declared: &undeclared}
	if shown := TierCommentBody(&judgment, nil, nil); !strings.Contains(shown, "  - 검증 강도 부족: 등록 검사에 정적 검사(type 또는 lint)와 "+
		"테스트(test)가 없습니다 (선언된 종류 other). 종류를 선언한 검사가 없어 이 표시는 등급을 바꾸지 않습니다.\n") {
		t.Errorf("no kind declared:\n%s", shown)
	}
	judgment.VerificationStrength = &cstore.VerificationStrength{Kinds: []cstore.CheckKind{cstore.Lint},
		Missing: []cstore.VerificationGap{cstore.VerificationGapTest}, Declared: &declared}
	if shown := TierCommentBody(&judgment, nil, nil); !strings.Contains(shown, "  - 검증 강도 부족: 등록 검사에 테스트(test)가 없습니다 "+
		"(선언된 종류 lint). 검사 종류를 선언한 프로젝트라 검증 근거 관점이 low가 아닙니다.\n") {
		t.Errorf("a declared gap:\n%s", shown)
	}
	judgment.VerificationStrength = &cstore.VerificationStrength{Kinds: []cstore.CheckKind{cstore.Lint, cstore.CheckKindTest},
		Missing: []cstore.VerificationGap{}}
	if strong := TierCommentBody(&judgment, nil, nil); !strings.Contains(strong, "  - 검증 강도: 정적 검사와 테스트 있음 (선언된 종류 lint, test)") {
		t.Errorf("strong strength:\n%s", strong)
	}
	judgment.VerificationStrength = &cstore.VerificationStrength{Kinds: []cstore.CheckKind{cstore.CheckKindTest},
		Missing: []cstore.VerificationGap{cstore.Static}}
	if partial := TierCommentBody(&judgment, nil, nil); !strings.Contains(partial, "등록 검사에 정적 검사(type 또는 lint)가 없습니다 (선언된 종류 test)") {
		t.Errorf("a missing static check:\n%s", partial)
	}
}
