package reviewtier

import (
	"reflect"
	"slices"
	"strings"
	"testing"

	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
)

// The cases of tests/review-tier-rules.test.ts, tests/automation.test.ts and tests/ci-repair.test.ts that
// judge a tier. Where the TypeScript test builds its facts with the review feature's fact reader, the Go test
// states the facts that test asserts the reader produced.

func unknownDependency(paths ...string) func(*cstore.TierFacts) {
	return func(f *cstore.TierFacts) { f.Dependencies.Unknown = paths }
}

func citedFacts(over ...func(*cstore.TierFacts)) cstore.TierFacts {
	return facts(append([]func(*cstore.TierFacts){func(f *cstore.TierFacts) {
		f.Paths = []string{"src/orders.ts"}
		f.Similar = covered(location("src/list.ts"))
	}}, over...)...)
}

func TestReadsAnUnconfirmedDependencyAsUnknownNoveltyAndHigh(t *testing.T) {
	// Manifests it cannot compare, code that brings in external code and registered declaration formats.
	for _, path := range []string{
		"packages/app/pubspec.yaml", "deno.json", "Package.swift", "build.sbt", "mix.exs", "app.gemspec",
		"setup.cfg", "requirements.in", "environment.yml", "vcpkg.json", "charts/app/Chart.yaml", "CMakeLists.txt",
		"meson.build", "BUILD.bazel", "jsr.json", "App.podspec", "build.zig.zon", "src/orders.ts", "public/index.html",
		"scripts/report.py", ".config/dotnet-tools.json",
	} {
		judged := judge(citedFacts(unknownDependency(path)), outsideLane())
		expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceUnknown)
		expectContains(t, judged.Perspectives.Novelty.Reasons, path)
		expectTier(t, judged, High)
	}
}

func TestJudgesAnAddedDependencyOrANewPackagePathHigh(t *testing.T) {
	for _, value := range []cstore.TierFacts{
		facts(func(f *cstore.TierFacts) { f.Dependencies.Added = []string{"left-pad"} }),
		facts(func(f *cstore.TierFacts) { f.NewPaths = []string{"packages/b"} }),
	} {
		judged := judge(value, review())
		expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceHigh)
		expectTier(t, judged, High)
	}
}

func TestJudgesARequirementsEntryANewDependency(t *testing.T) {
	for _, name := range []string{"requests", "flask-login", "ruff", "urllib3", "idna"} {
		judged := judge(citedFacts(func(f *cstore.TierFacts) { f.Dependencies.Added = []string{name} }), outsideLane())
		expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceHigh)
		expectContains(t, judged.Perspectives.Novelty.Reasons, "새 외부 의존성: "+name)
		expectTier(t, judged, High)
	}
}

func TestJudgesAnUnconfirmedRequirementsLineOrDependencySourceHigh(t *testing.T) {
	// Requirements lines it cannot compare, changed sources of a dependency, an unreadable base manifest, a git
	// submodule, a nested pip list and Gradle declarations.
	for _, paths := range [][]string{
		{"requirements.txt"}, {"requirements/prod.txt"}, {"tools.in"}, {"package.json"}, {"composer.json"},
		{"go.mod"}, {".gitmodules", "vendor/payments-sdk"}, {"vendor/payments-sdk"}, {"deps/shared/core.list"},
		{"gradle/dependencies.gradle"}, {"catalogs/app.toml"}, {"buildSrc/src/main/kotlin/Deps.kt"},
	} {
		judged := judge(citedFacts(unknownDependency(paths...)), outsideLane())
		if tier := judged.Perspectives.Novelty.Tier; tier != cstore.ImportanceHigh && tier != cstore.ImportanceUnknown {
			t.Fatalf("%v: novelty %s", paths, tier)
		}
		expectTier(t, judged, High)
	}
}

func TestJudgesCodeWithoutANewDependencyByItsCitation(t *testing.T) {
	judged := judge(citedFacts(), outsideLane())
	expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceMedium)
	expectTier(t, judged, Medium)
}

func TestJudgesANewDependencyTheReviewReportsHigh(t *testing.T) {
	reported := judge(citedFacts(), review(func(r *cstore.PullReview) { r.FastLane, r.NewDependency = nil, ptr(true) }))
	expectPerspective(t, reported, cstore.Novelty, cstore.ImportanceHigh)
	expectHas(t, reported.Perspectives.Novelty.Reasons, "리뷰가 새 외부 의존성을 지적했습니다.")
	expectTier(t, reported, High)
	// Also for a change the fast lane would otherwise take as low.
	expectPerspective(t, judge(facts(), review()), cstore.Novelty, cstore.ImportanceLow)
	laned := judge(facts(), review(func(r *cstore.PullReview) { r.NewDependency = ptr(true) }))
	expectPerspective(t, laned, cstore.Novelty, cstore.ImportanceHigh)
	expectTier(t, laned, High)
}

func TestJudgesByTheFactsWhenTheReviewReportsNoDependencyOrCannotTell(t *testing.T) {
	for _, reported := range []*bool{ptr(false), nil} {
		judged := judge(citedFacts(), review(func(r *cstore.PullReview) { r.FastLane, r.NewDependency = nil, reported }))
		expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceMedium)
		expectTier(t, judged, Medium)
	}
}

func ciChange(over ...func(*cstore.TierFacts)) cstore.TierFacts {
	return facts(append([]func(*cstore.TierFacts){func(f *cstore.TierFacts) {
		f.Paths = []string{".github/workflows/ci.yml"}
		f.Fixed = []cstore.TierFactsFixed{{Category: cstore.Ci, Paths: []string{".github/workflows/ci.yml"}}}
	}}, over...)...)
}

func TestClearsAFixedCategoryPresumptionOnlyWithMatchedEvidence(t *testing.T) {
	for _, matched := range []*bool{nil, ptr(false)} {
		judged := judge(ciChange(func(f *cstore.TierFacts) { f.Weakening.EvidenceMatched = matched }), clearing("Only reorganises CI.", ev))
		if !judged.Weakening.Weakens {
			t.Fatal("an unmatched clearing cleared the presumption")
		}
		expectContains(t, judged.Weakening.Reasons, "고정 상향 범주를 바꾸었습니다.")
		expectTier(t, judged, High)
	}
	judged := judge(ciChange(func(f *cstore.TierFacts) { f.Weakening.EvidenceMatched = ptr(true) }), clearing("Only reorganises CI.", ev))
	if judged.Weakening.Weakens {
		t.Fatalf("matched evidence did not clear: %q", judged.Weakening.Reasons)
	}
	// The change still is a fixed category.
	expectTier(t, judged, High)
}

func TestKeepsARemovedRequiredCheckWeakeningWhateverTheReviewSays(t *testing.T) {
	for _, removed := range []string{".github/workflows/ci.yml test", "Jenkinsfile test (작업 단위로 판정하지 못함)", "MILO.md requiredCi lint"} {
		value := ciChange(func(f *cstore.TierFacts) {
			f.Weakening.RemovedChecks = []string{removed}
			f.Weakening.EvidenceMatched = ptr(true)
		})
		judged := judge(value, clearing("Only reorganises CI.", ev))
		if !judged.Weakening.Weakens {
			t.Fatal("a removed check was cleared")
		}
		expectHas(t, judged.Weakening.Reasons, "등록 검사 또는 필수 CI 제거: "+removed)
	}
}

func TestPresumesAChangedAssertionWeakeningUntilMatchedEvidenceClearsIt(t *testing.T) {
	path := "tests/total.test.ts"
	changed := facts(func(f *cstore.TierFacts) { f.Weakening.ChangedAssertions = []string{path} })
	judged := judge(changed, review())
	if !judged.Weakening.Weakens {
		t.Fatal("unmatched evidence cleared a changed assertion")
	}
	expectContains(t, judged.Weakening.Reasons, "테스트 단언을 지우거나 바꿨습니다: "+path)
	changed.Weakening.EvidenceMatched = ptr(true)
	if judge(changed, clearing("Only renames.", ev)).Weakening.Weakens {
		t.Fatal("matched evidence did not clear a changed assertion")
	}
	// A net decrease stays weakening.
	decreased := facts(func(f *cstore.TierFacts) {
		f.Weakening.RemovedAssertions = []string{path}
		f.Weakening.EvidenceMatched = ptr(true)
	})
	if !judge(decreased, clearing("Kept.", ev)).Weakening.Weakens {
		t.Fatal("matched evidence cleared removed assertions")
	}
}

func TestReadsADeletedTestLineOfAnyLanguageAsWeakening(t *testing.T) {
	for _, path := range []string{"tests/OrderTests.cs", "orders/order_test.go", "src/test/kotlin/OrderTest.kt", "src/lib.rs"} {
		for _, removed := range []bool{true, false} {
			value := facts(func(f *cstore.TierFacts) {
				if removed {
					f.Weakening.RemovedAssertions = []string{path}
				} else {
					f.Weakening.ChangedAssertions = []string{path}
				}
			})
			judged := judge(value, silent())
			if !judged.Weakening.Weakens || judged.FastLane != nil {
				t.Fatalf("%s: weakening %v, lane %v", path, judged.Weakening, judged.FastLane)
			}
			expectTier(t, judged, High)
			expectHas(t, judged.Reasons, "약화 변경입니다. Milo는 병합하지 않으며 사람이 직접 병합해야 합니다.")
		}
	}
	// Without a signal there is no weakening.
	if judge(facts(), silent()).Weakening.Weakens {
		t.Fatal("an added test weakened")
	}
}

func TestReadsADeletedTestAsWeakening(t *testing.T) {
	for _, path := range []string{"Tests/AppTests/OrderTests.swift", "orders/tests.py", "src/lib.rs", "src/snapshots/orders__total.snap"} {
		judged := judge(facts(func(f *cstore.TierFacts) { f.Weakening.DeletedTests = []string{path} }), silent())
		if !judged.Weakening.Weakens {
			t.Fatal("a deleted test did not weaken")
		}
		expectTier(t, judged, High)
	}
}

func TestPresumesADeletedTestLineWeakeningUntilMatchedReviewEvidenceClearsIt(t *testing.T) {
	path := "tests/order.test.ts"
	value := facts(func(f *cstore.TierFacts) { f.Weakening.ChangedAssertions = []string{path} })
	if !judge(value, silent()).Weakening.Weakens {
		t.Fatal("a silent review cleared it")
	}
	value.Weakening.EvidenceMatched = ptr(true)
	if judge(value, clearing("Seeding moved to setup.", ev)).Weakening.Weakens {
		t.Fatal("matched evidence did not clear")
	}
}

func TestNamesOnlyTheRemovedAssertionWhenTheReviewClaimsTestsMoved(t *testing.T) {
	value := facts(func(f *cstore.TierFacts) {
		f.Weakening.RemovedAssertions = []string{"src/lib.rs"}
		f.Weakening.EvidenceMatched = ptr(true)
	})
	got := judge(value, clearing("Tests moved.", ev)).Weakening
	if want := (cstore.PullTierJudgmentWeakening{Weakens: true, Reasons: []string{"테스트 단언 삭제: src/lib.rs"}}); !reflect.DeepEqual(got, want) {
		t.Fatalf("weakening %v, want %v", got, want)
	}
}

func TestTreatsTheFactoryDefinitionAsInstructionsAndCi(t *testing.T) {
	categories := BuiltInFixedCategories(domain.FactoryPath)
	if domain.FactoryPath != "MILO.md" || !slices.Contains(categories, cstore.Instructions) || !slices.Contains(categories, cstore.Ci) {
		t.Fatalf("%s: %v", domain.FactoryPath, categories)
	}
	value := facts(func(f *cstore.TierFacts) {
		f.Paths = []string{domain.FactoryPath}
		f.Fixed = []cstore.TierFactsFixed{
			{Category: cstore.Instructions, Paths: []string{domain.FactoryPath}}, {Category: cstore.Ci, Paths: []string{domain.FactoryPath}},
		}
		f.Weakening.EvidenceMatched = ptr(true)
	})
	for _, rubric := range []*cstore.ActiveRubric{activeRubric(), nil} {
		judged := judge(value, clearing("Only rewords the prompt.", ev), withRubric(rubric))
		expectTier(t, judged, High)
		// A prompt change keeps every gate, so matched evidence clears the presumption.
		if want := (cstore.PullTierJudgmentWeakening{Weakens: false, Reasons: []string{}}); !reflect.DeepEqual(judged.Weakening, want) {
			t.Fatalf("weakening %v", judged.Weakening)
		}
	}
	value.Weakening.EvidenceMatched = ptr(false)
	if !judge(value, review()).Weakening.Weakens {
		t.Fatal("unmatched evidence cleared a factory definition change")
	}
}

func TestJudgesAllFourPerspectivesWithTheReviewReasonsAndEvidence(t *testing.T) {
	judged := judge(facts(), review())
	for _, which := range Perspectives {
		got := perspective(judged, which)
		if got.Tier != cstore.ImportanceLow || !slices.Contains(got.Reasons, "review reason") ||
			!reflect.DeepEqual(got.Evidence, []cstore.Evidence{ev}) {
			t.Fatalf("%s: %+v", which, got)
		}
	}
	expectTier(t, judged, Low)
	if judged.FastLane == nil || *judged.FastLane != "docs" {
		t.Fatalf("fast lane %v", judged.FastLane)
	}
}

func TestLeavesAPerspectiveTheReviewOmittedOrJudgedTwiceUnknown(t *testing.T) {
	omitted := review(func(r *cstore.PullReview) {
		r.Perspectives = slices.DeleteFunc(r.Perspectives, func(p cstore.PerspectiveReview) bool { return p.Perspective == cstore.Complexity })
	})
	missing := judge(facts(), omitted)
	expectPerspective(t, missing, cstore.Complexity, cstore.ImportanceUnknown)
	expectHas(t, missing.Perspectives.Complexity.Reasons, "리뷰 출력에 이 관점의 판정이 없습니다.")
	expectTier(t, missing, High)
	if !missing.UnknownOnly {
		t.Fatal("not unknown only")
	}
	twice := review(func(r *cstore.PullReview) {
		r.Perspectives = append(r.Perspectives, cstore.PerspectiveReview{
			Perspective: cstore.Verification, Tier: cstore.ImportanceLow, Reasons: []string{"again"}, Evidence: []cstore.Evidence{ev},
		})
	})
	expectPerspective(t, judge(facts(), twice), cstore.Verification, cstore.ImportanceUnknown)
	expectTier(t, judge(facts(), nil), High)
}

func TestRecordsTheRubricConditionsWithTheActualValues(t *testing.T) {
	judged := judge(facts(func(f *cstore.TierFacts) { f.Lines, f.Files = 7, 2 }), review())
	if want := []string{
		"변경 행 7 (low ≤ 10, medium ≤ 100)", "변경 파일 2 (low ≤ 2, medium ≤ 10)", "업무 경계 1 (low ≤ 1, medium ≤ 2)",
	}; !slices.Equal(judged.Perspectives.Complexity.Conditions, want) {
		t.Fatalf("complexity conditions %q", judged.Perspectives.Complexity.Conditions)
	}
	if got := judged.Perspectives.Business.Conditions; !slices.Equal(got, []string{"닿는 업무 경계 orders · 중요도 low"}) {
		t.Fatalf("business conditions %q", got)
	}
	if got := judged.Perspectives.Verification.Conditions; !slices.Equal(got, []string{"같은 변경의 시나리오 실행 근거: s1"}) {
		t.Fatalf("verification conditions %q", got)
	}
	verified := cstore.SimilarLocation{Path: "docs/a.md", StartLine: 1, EndLine: 3, Reason: "same wording"}
	novelty := judge(facts(func(f *cstore.TierFacts) { f.Similar = covered(verified) }), outsideLane()).Perspectives.Novelty
	if !slices.Equal(novelty.Conditions, []string{"확인된 유사 구현: docs/a.md:1-3"}) {
		t.Fatalf("novelty conditions %q", novelty.Conditions)
	}
}

func TestMakesBusinessHighForACoreContextOrRule(t *testing.T) {
	for _, change := range []func(*cstore.TierFacts){
		func(f *cstore.TierFacts) { f.Boundaries.Contexts = []string{"orders", "payments"} },
		func(f *cstore.TierFacts) { f.Boundaries.Rules = []string{"refund-window"} },
		func(f *cstore.TierFacts) { f.Boundaries.Contexts = []string{"payments"} },
	} {
		judged := judge(facts(change), review())
		expectPerspective(t, judged, cstore.Business, cstore.ImportanceHigh)
		expectContains(t, judged.Perspectives.Business.Reasons, "핵심 업무 경계·규칙을 바꿉니다")
		expectTier(t, judged, High)
	}
}

func TestKeepsBusinessUnconfirmedForAnAdoptedTermThatStatesNoImportance(t *testing.T) {
	value := facts(func(f *cstore.TierFacts) {
		f.Boundaries.Importance, f.Boundaries.Unconfirmed, f.OntologyReady = cstore.ImportanceUnknown, ptr(true), false
	})
	// The review claims low importance with evidence; it cannot establish what the adopted model left open.
	judged := judge(value, review())
	expectPerspective(t, judged, cstore.Business, cstore.ImportanceUnknown)
	expectTier(t, judged, High)
	if judged.FastLane != nil {
		t.Fatal("a lane held")
	}
	stated := facts(func(f *cstore.TierFacts) { f.Boundaries.Unconfirmed = ptr(false) })
	expectPerspective(t, judge(stated, review()), cstore.Business, cstore.ImportanceLow)
}

func TestComparesTheActualSizeAndStructuralEffectsWithTheRubricBounds(t *testing.T) {
	cases := []struct {
		facts  cstore.TierFacts
		review *cstore.PullReview
		want   cstore.Importance
	}{
		{facts(func(f *cstore.TierFacts) { f.Lines, f.Files = 10, 2 }), review(), cstore.ImportanceLow},
		{facts(func(f *cstore.TierFacts) { f.Lines = 11 }), review(), cstore.ImportanceMedium},
		{facts(func(f *cstore.TierFacts) { f.Files = 3 }), review(), cstore.ImportanceMedium},
		{facts(func(f *cstore.TierFacts) { f.Lines = 101 }), review(), cstore.ImportanceHigh},
		{facts(func(f *cstore.TierFacts) { f.Files = 11 }), review(), cstore.ImportanceHigh},
		{facts(func(f *cstore.TierFacts) { f.Boundaries.Contexts = []string{"orders", "stock", "shipping"} }), review(), cstore.ImportanceHigh},
		{facts(func(f *cstore.TierFacts) {
			f.Special = []cstore.TierFactsSpecial{{Path: "docs/logo.png", Kind: cstore.Binary}}
		}), review(), cstore.ImportanceMedium},
		{facts(), review(func(r *cstore.PullReview) { r.Effects = []cstore.ReviewEffect{cstore.Concurrency} }), cstore.ImportanceMedium},
	}
	for i, c := range cases {
		if got := judge(c.facts, c.review).Perspectives.Complexity.Tier; got != c.want {
			t.Fatalf("case %d: complexity %s, want %s", i, got, c.want)
		}
	}
	expectPerspective(t, judge(facts(), review(), withRubric(nil)), cstore.Complexity, cstore.ImportanceUnknown)
}

func TestNeverLetsAReviewEstablishImportanceWhileTheAdoptedMeaningIsUnconfirmed(t *testing.T) {
	value := facts(func(f *cstore.TierFacts) {
		f.Lines = 1
		f.Boundaries.Importance, f.Boundaries.Unconfirmed = cstore.ImportanceUnknown, ptr(true)
		f.Similar.Units = []cstore.TierFactsSimilarUnit{}
		f.Behaviors = cstore.TierFactsBehaviors{ScenarioIDS: []string{}, Covered: false}
		f.OntologyReady = false
	})
	assessment := review(func(r *cstore.PullReview) {
		r.Perspectives = []cstore.PerspectiveReview{{
			Perspective: cstore.Business, Tier: cstore.ImportanceLow, Reasons: []string{"Wording only."}, Evidence: []cstore.Evidence{},
		}}
		r.Effects, r.FastLane = []cstore.ReviewEffect{}, nil
	})
	expectPerspective(t, judge(value, assessment, withRubric(nil), withReview(nil)), cstore.Business, cstore.ImportanceUnknown)
	value.Boundaries.Unconfirmed = ptr(false)
	expectPerspective(t, judge(value, assessment, withRubric(nil), withReview(nil)), cstore.Business, cstore.ImportanceLow)
}

func TestStopsAJudgmentForAReviewThatDidNotFinishAtHigh(t *testing.T) {
	judged := judge(facts(), nil, withRubric(nil), withReview(nil), withStopped("리뷰 작업을 마치지 못했습니다."))
	if judged.Status != cstore.Stopped || judged.FastLane != nil {
		t.Fatalf("status %s, lane %v", judged.Status, judged.FastLane)
	}
	expectTier(t, judged, High)
}

func TestJudgesNoveltyHighWithoutAVerifiedCitation(t *testing.T) {
	for _, rejected := range []string{"", "기준 커밋에 없는 위치입니다.", "기준 커밋의 파일에 없는 행 범위입니다.", "변경 파일과 다른 업무 경계·패키지의 위치입니다."} {
		value := facts(func(f *cstore.TierFacts) {
			f.Paths = []string{"packages/orders/src/lookup.ts"}
			f.Similar.Units = []cstore.TierFactsSimilarUnit{unit("packages/orders", cstore.TierFactsSimilarUnitStatusMissing)}
			if rejected != "" {
				f.Similar.Rejected = []cstore.TierFactsSimilarRejected{{Path: "packages/x.ts", Reason: rejected}}
			}
		})
		judged := judge(value, outsideLane())
		expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceHigh)
		expectContains(t, judged.Perspectives.Novelty.Reasons, "확인된 유사 구현이 없습니다")
		expectTier(t, judged, High)
	}
}

func TestJudgesNoveltyMediumWithAVerifiedCitationOutsideTheLane(t *testing.T) {
	judged := judge(facts(func(f *cstore.TierFacts) {
		f.Paths = []string{"packages/orders/src/lookup.ts"}
		f.Similar = units(covered(location("packages/orders/src/list.ts")), unit("packages/orders", cstore.TierFactsSimilarUnitStatusVerified))
	}), outsideLane())
	expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceMedium)
	expectTier(t, judged, Medium)
	if judged.FastLane != nil {
		t.Fatal("a lane held")
	}
}

func TestTakesAChangeTypeClaimAsLowOnlyInsideTheCheckableLaneConditions(t *testing.T) {
	claimed := review()
	uncited := judge(facts(func(f *cstore.TierFacts) { f.Paths = []string{"src/new-feature.ts"} }), claimed)
	expectPerspective(t, uncited, cstore.Novelty, cstore.ImportanceHigh)
	expectContains(t, uncited.Perspectives.Novelty.Reasons, "변경 유형 일치 주장을 받지 않습니다")
	expectTier(t, uncited, High)
	cited := judge(facts(func(f *cstore.TierFacts) {
		f.Paths, f.Similar = []string{"src/new-feature.ts"}, covered(location("docs/a.md"))
	}), claimed)
	expectPerspective(t, cited, cstore.Novelty, cstore.ImportanceMedium)
	expectTier(t, cited, Medium)
	for _, change := range []func(*cstore.TierFacts){
		func(f *cstore.TierFacts) { f.Paths = []string{"docs/adr/0001.md"} },
		func(f *cstore.TierFacts) { f.Lines = 11 },
		func(f *cstore.TierFacts) { f.Files = 3 },
	} {
		expectPerspective(t, judge(facts(change), claimed), cstore.Novelty, cstore.ImportanceHigh)
	}
	// A claim without evidence for the novelty judgment is no confirmation either.
	unsupported := review(func(r *cstore.PullReview) {
		for i := range r.Perspectives {
			if r.Perspectives[i].Perspective == cstore.Novelty {
				r.Perspectives[i].Evidence = []cstore.Evidence{}
			}
		}
	})
	expectPerspective(t, judge(facts(), unsupported), cstore.Novelty, cstore.ImportanceHigh)
	inside := judge(facts(), claimed)
	if !slices.Equal(inside.Perspectives.Novelty.Conditions, []string{"바로 머지 범주 변경 유형 일치: docs"}) {
		t.Fatalf("conditions %q", inside.Perspectives.Novelty.Conditions)
	}
	expectPerspective(t, inside, cstore.Novelty, cstore.ImportanceLow)
	expectTier(t, inside, Low)
	// A test file the change adds is measured by neither the lane nor the size bounds.
	tested := facts(func(f *cstore.TierFacts) {
		f.Lines, f.Files = 42, 3
		f.Paths = []string{"docs/guide.md", "tests/guide.test.js", "tests/guide-more.test.js"}
		f.AddedTests = &cstore.TierFactsAddedTests{Paths: []string{"tests/guide.test.js", "tests/guide-more.test.js"}, Lines: 40}
	})
	judged := judge(tested, claimed)
	expectTier(t, judged, Low)
	expectContains(t, judged.Perspectives.Complexity.Conditions, "새 테스트 파일 2개")
	tested.AddedTests = &cstore.TierFactsAddedTests{Paths: []string{}, Lines: 0}
	counted := judge(tested, claimed)
	expectPerspective(t, counted, cstore.Novelty, cstore.ImportanceHigh)
	if counted.Perspectives.Complexity.Tier == cstore.ImportanceLow {
		t.Fatal("counted tests stayed low")
	}
	// A path the lane excludes keeps it out, also when it is an added test.
	excluded := facts(func(f *cstore.TierFacts) {
		f.Lines, f.Files = 3, 2
		f.Paths = []string{"docs/guide.md", "docs/adr/guide.test.md"}
		f.AddedTests = &cstore.TierFactsAddedTests{Paths: []string{"docs/adr/guide.test.md"}, Lines: 1}
	})
	expectPerspective(t, judge(excluded, claimed), cstore.Novelty, cstore.ImportanceHigh)
}

func TestNeedsAVerifiedCitationForEveryUnitTheChangeTouches(t *testing.T) {
	verified, missing := cstore.TierFactsSimilarUnitStatusVerified, cstore.TierFactsSimilarUnitStatusMissing
	cases := []struct {
		units  []cstore.TierFactsSimilarUnit
		want   cstore.Importance
		reason string
	}{
		{[]cstore.TierFactsSimilarUnit{unit("packages/orders", verified), unit("packages/billing", missing)}, cstore.ImportanceHigh, "확인된 유사 구현이 없는 단위가 있습니다: packages/billing"},
		{[]cstore.TierFactsSimilarUnit{unit("src/Orders", verified), unit("src/Billing", missing)}, cstore.ImportanceHigh, "확인된 유사 구현이 없는 단위가 있습니다: src/Billing"},
		{[]cstore.TierFactsSimilarUnit{unit("packages/orders", verified), unit("packages/billing", verified)}, cstore.ImportanceMedium, ""},
		{[]cstore.TierFactsSimilarUnit{unit("업무 경계 orders", verified), unit("업무 경계 billing", missing)}, cstore.ImportanceHigh, ""},
		{[]cstore.TierFactsSimilarUnit{unit("업무 경계 orders", verified), unit("src/notes.ts", missing)}, cstore.ImportanceHigh, ""},
		{[]cstore.TierFactsSimilarUnit{unit("업무 경계 orders", verified)}, cstore.ImportanceMedium, ""},
	}
	for _, c := range cases {
		judged := judge(facts(func(f *cstore.TierFacts) {
			f.Paths = []string{"packages/orders/src/lookup.ts"}
			f.Similar = units(covered(location("packages/orders/src/list.ts")), c.units...)
		}), outsideLane())
		expectPerspective(t, judged, cstore.Novelty, c.want)
		expectTier(t, judged, Tier(c.want))
		if c.reason != "" {
			expectContains(t, judged.Perspectives.Novelty.Reasons, c.reason)
		}
	}
	// A citation of another package verifies nothing, and a project the base lacks is a new package path.
	other := judge(facts(func(f *cstore.TierFacts) {
		f.Similar.Rejected = []cstore.TierFactsSimilarRejected{{Path: "packages/billing/src/pay.ts", Reason: "변경 파일과 다른 업무 경계·패키지의 위치입니다."}}
		f.Similar.Units = []cstore.TierFactsSimilarUnit{unit("packages/orders", missing)}
	}), outsideLane())
	expectPerspective(t, other, cstore.Novelty, cstore.ImportanceHigh)
	created := judge(facts(func(f *cstore.TierFacts) {
		f.NewPaths, f.Similar = []string{"src/Shipping"}, covered(location("src/Orders/List.cs"))
	}), outsideLane())
	expectPerspective(t, created, cstore.Novelty, cstore.ImportanceHigh)
	expectTier(t, created, High)
}

func TestLeavesNoveltyUnknownWhenACitedLocationCouldNotBeRead(t *testing.T) {
	large := "packages/orders/src/catalog.ts"
	value := facts(func(f *cstore.TierFacts) {
		f.Paths = []string{"packages/orders/src/lookup.ts"}
		f.Similar.Unchecked = []cstore.TierFactsSimilarUnchecked{{Path: large, Reason: "파일 크기가 개별 분석 한도를 초과합니다."}}
		f.Similar.Units = []cstore.TierFactsSimilarUnit{unit("packages/orders", cstore.Unchecked)}
	})
	judged := judge(value, outsideLane())
	expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceUnknown)
	expectContains(t, judged.Perspectives.Novelty.Reasons, "인용 위치를 확인하지 못했습니다: "+large)
	expectTier(t, judged, High)
	if !judged.UnknownOnly || ValidationOutcome(&judged, Medium) != cstore.TierValidationRowOutcomeUnknown {
		t.Fatalf("unknown only %v", judged.UnknownOnly)
	}
	// A readable citation of the same unit still verifies it.
	value.Similar.Verified = []cstore.SimilarLocation{location("packages/orders/src/list.ts")}
	value.Similar.Units = []cstore.TierFactsSimilarUnit{unit("packages/orders", cstore.TierFactsSimilarUnitStatusVerified)}
	expectPerspective(t, judge(value, outsideLane()), cstore.Novelty, cstore.ImportanceMedium)
}

func TestLeavesNoveltyUnconfirmedWhenAChangedFilesUnitCannotBeDetermined(t *testing.T) {
	stray := "packages/orders/src/stray.ts"
	judged := judge(facts(func(f *cstore.TierFacts) {
		f.Similar = units(covered(location("packages/orders/src/list.ts")),
			unit("packages/orders", cstore.TierFactsSimilarUnitStatusVerified), unit(stray, cstore.Undetermined))
	}), outsideLane())
	expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceUnknown)
	expectContains(t, judged.Perspectives.Novelty.Reasons, "패키지·서비스 단위를 정하지 못한 변경 파일: "+stray)
	expectTier(t, judged, High)
}

func TestMakesAFixedCategoryHighWhateverTheOtherPerspectivesSay(t *testing.T) {
	samples := map[string]cstore.FixedCategory{
		"src/auth/session.ts": cstore.Permissions, "AGENTS.md": cstore.Instructions, ".github/workflows/ci.yml": cstore.Ci,
		"config/policies/merge.yaml": cstore.FixedCategoryPolicy, "docs/adr/orders/0001-order.md": cstore.Contracts,
		"infra/main.tf": cstore.Infrastructure, "db/migrations/001.sql": cstore.FixedCategoryStorage,
	}
	for path, category := range samples {
		if !slices.Contains(BuiltInFixedCategories(path), category) {
			t.Fatalf("%s is not built-in %s: %v", path, category, BuiltInFixedCategories(path))
		}
		value := facts(func(f *cstore.TierFacts) {
			f.Paths = []string{path}
			f.Fixed = []cstore.TierFactsFixed{{Category: category, Paths: []string{path}}}
		})
		// The review names no category and claims the fast lane; the designated location decides.
		judged := judge(value, review())
		if len(judged.Fixed) != 1 || judged.Fixed[0].Category != category || judged.FastLane != nil {
			t.Fatalf("%s: fixed %v, lane %v", path, judged.Fixed, judged.FastLane)
		}
		expectContains(t, judged.Reasons, "고정 상향 범주")
		expectTier(t, judged, High)
	}
}

func TestAppliesTheFixedCategoryTheReviewFound(t *testing.T) {
	found := judge(facts(), review(func(r *cstore.PullReview) {
		r.FixedCategories = []cstore.PullReviewFixedCategory{{Category: cstore.Permissions, Reason: "widens access", Evidence: []cstore.Evidence{ev}}}
	}))
	want := []cstore.PullTierJudgmentFixed{{Category: cstore.Permissions, Paths: []string{}, Reasons: []string{"widens access"}}}
	if !reflect.DeepEqual(found.Fixed, want) {
		t.Fatalf("fixed %v", found.Fixed)
	}
	expectTier(t, found, High)
}

func TestPresumesAFixedCategoryOrDeletedTestWeakeningUnlessClearedWithEvidence(t *testing.T) {
	ci := ciChange()
	for _, weakening := range []cstore.PullReviewWeakening{
		{Reasons: []string{}, Evidence: []cstore.Evidence{}},
		{Weakens: ptr(false), Reasons: []string{}, Evidence: []cstore.Evidence{ev}},
		{Weakens: ptr(false), Reasons: []string{"fine"}, Evidence: []cstore.Evidence{}},
	} {
		if !judge(ci, review(func(r *cstore.PullReview) { r.Weakening = weakening })).Weakening.Weakens {
			t.Fatalf("%+v cleared the presumption", weakening)
		}
	}
	judged := judge(facts(func(f *cstore.TierFacts) { f.Weakening.DeletedTests = []string{"tests/order.test.ts"} }), silent())
	expectContains(t, judged.Weakening.Reasons, "테스트를 지웠습니다: tests/order.test.ts.")
	expectTier(t, judged, High)
	expectHas(t, judged.Reasons, "약화 변경입니다. Milo는 병합하지 않으며 사람이 직접 병합해야 합니다.")
}

func TestJudgesHighWhenExactlyOnePerspectiveIsHigh(t *testing.T) {
	for _, which := range Perspectives {
		expectTier(t, judge(facts(), review(withPerspective(which, cstore.ImportanceHigh))), High)
	}
}

func TestJudgesHighWhenAnyPerspectiveIsUnknown(t *testing.T) {
	judged := judge(facts(), review(withPerspective(cstore.Verification, cstore.ImportanceUnknown)))
	expectTier(t, judged, High)
	if !judged.UnknownOnly {
		t.Fatal("not unknown only")
	}
	expectHas(t, judged.Reasons, "미확인 관점이 있어 high입니다.")
}

func TestJudgesMediumForAnAllLowChangeThatMissesTheFastLane(t *testing.T) {
	outside := judge(facts(func(f *cstore.TierFacts) {
		f.Paths, f.Similar = []string{"src/order.ts"}, covered(location("src/a.ts"))
	}), outsideLane())
	expectTier(t, outside, Medium)
	if outside.FastLane != nil {
		t.Fatal("a lane held")
	}
	similar := func(f *cstore.TierFacts) { f.Similar = covered(location("docs/a.md")) }
	unconfirmed := judge(facts(similar), review(func(r *cstore.PullReview) {
		r.FastLane = &cstore.PullReviewFastLane{Name: "docs", ChangeTypeMatches: ptr(true), Reason: "x"}
	}))
	for _, which := range Perspectives {
		expectPerspective(t, unconfirmed, which, cstore.ImportanceLow)
	}
	expectTier(t, unconfirmed, Medium)
	expectContains(t, unconfirmed.Reasons, "리뷰가 범주의 목적과 일치함을 확인하지 않았습니다.")
	laneless := activeRubric()
	laneless.Rubric.FastLanes = []cstore.FastLane{}
	judged := judge(facts(similar), review(), withRubric(laneless))
	expectPerspective(t, judged, cstore.Novelty, cstore.ImportanceMedium)
	expectTier(t, judged, Medium)
}

func TestNeverJudgesLowWithAnotherReviewRevisionThanTheValidatedOne(t *testing.T) {
	others := []*cstore.ReviewRevision{
		{ProfileID: "p", ProfileRevision: 2, Model: "m"}, {ProfileID: "other", ProfileRevision: 1, Model: "m"},
		{ProfileID: "p", ProfileRevision: 1, Model: "other-model"}, nil,
	}
	for _, other := range others {
		expectTier(t, judge(facts(), review(), withReview(other)), Medium)
	}
	unvalidated := activeRubric()
	unvalidated.ValidatedReview = nil
	expectTier(t, judge(facts(), review(), withRubric(unvalidated)), Medium)
}

func TestLeavesTheDiffBasedPerspectivesUnknownWhenTheDiffWasNotReadCompletely(t *testing.T) {
	judged := judge(facts(func(f *cstore.TierFacts) { f.Complete = false }), review())
	for _, which := range []cstore.ReviewPerspective{cstore.Business, cstore.Complexity, cstore.Novelty} {
		expectPerspective(t, judged, which, cstore.ImportanceUnknown)
	}
	expectTier(t, judged, High)
}

func TestNamesTheFailedReadWhenTheSnapshotsCouldNotBeRead(t *testing.T) {
	judged := judge(facts(func(f *cstore.TierFacts) { f.Complete, f.Unread = false, ptr("변경 조회에 실패했습니다.") }), review())
	for _, which := range []cstore.ReviewPerspective{cstore.Business, cstore.Complexity, cstore.Novelty} {
		expectPerspective(t, judged, which, cstore.ImportanceUnknown)
		expectHas(t, perspective(judged, which).Reasons, "변경 조회에 실패했습니다.")
	}
	expectHas(t, judged.Reasons, "변경 조회에 실패했습니다.")
	expectTier(t, judged, High)
	if judged.Status != cstore.Judged || !judged.UnknownOnly || ValidationOutcome(&judged, Low) != cstore.TierValidationRowOutcomeUnknown {
		t.Fatalf("status %s, unknown only %v", judged.Status, judged.UnknownOnly)
	}
}

func TestKeepsAnEffectTheLaneDoesNotAllowAboveLow(t *testing.T) {
	for _, effects := range [][]cstore.ReviewEffect{
		{cstore.ReviewEffectRuntime}, {cstore.ReviewEffectDocumentation, cstore.ReviewEffectInterface},
	} {
		judged := judge(facts(), review(func(r *cstore.PullReview) { r.Effects = effects }))
		expectTier(t, judged, Medium)
		expectContains(t, judged.Reasons, "범주가 허용하지 않은 영향")
	}
	expectTier(t, judge(facts(), review()), Low)
	wider := activeRubric()
	wider.Rubric.FastLanes[0].AllowedEffects = []cstore.FastLaneAllowedEffect{cstore.FastLaneAllowedEffectDocumentation, cstore.FastLaneAllowedEffectRuntime}
	expectTier(t, judge(facts(), review(func(r *cstore.PullReview) { r.Effects = []cstore.ReviewEffect{cstore.ReviewEffectRuntime} }), withRubric(wider)), Low)
}

func TestKeepsAStructuralEffectAboveLowWhateverTheLaneSays(t *testing.T) {
	judged := judge(facts(), review(func(r *cstore.PullReview) {
		r.Effects = []cstore.ReviewEffect{cstore.ReviewEffectDocumentation, cstore.ReviewEffectStorage}
	}))
	expectTier(t, judged, Medium)
}

func TestKeepsARenameBinaryOrGeneratedFileASeparateCharacteristic(t *testing.T) {
	for _, kind := range []cstore.FileKind{cstore.Renamed, cstore.Binary, cstore.Generated} {
		path := "docs/b.md"
		if kind == cstore.Binary {
			path = "docs/logo.png"
		}
		judged := judge(facts(func(f *cstore.TierFacts) {
			f.Lines, f.Paths, f.Special = 0, []string{path}, []cstore.TierFactsSpecial{{Path: path, Kind: kind}}
		}), review())
		expectPerspective(t, judged, cstore.Complexity, cstore.ImportanceMedium)
		expectContains(t, judged.Perspectives.Complexity.Reasons, "특수 변경: "+path+" ("+string(kind)+")")
		if judged.Tier == Low {
			t.Fatal("a special change stayed low")
		}
	}
}

func TestKeepsARepairRoundThatChangedChecksWeakening(t *testing.T) {
	assessment := review(func(r *cstore.PullReview) {
		r.Perspectives = []cstore.PerspectiveReview{}
		r.Weakening = cstore.PullReviewWeakening{Weakens: ptr(false), Reasons: []string{"Only reorganises CI jobs."}, Evidence: []cstore.Evidence{ev}}
		r.Importance, r.ImportanceEvidence, r.Effects, r.FastLane = cstore.ImportanceUnknown, []cstore.Evidence{}, []cstore.ReviewEffect{}, nil
	})
	for _, change := range []func(*cstore.TierFacts){
		func(f *cstore.TierFacts) { f.Weakening.RepairedChecks = []string{".github/workflows/ci.yml"} },
		func(f *cstore.TierFacts) { f.Weakening.RemovedChecks = []string{".github/workflows/ci.yml test"} },
	} {
		value := facts(change, func(f *cstore.TierFacts) { f.Weakening.EvidenceMatched = ptr(true) })
		if !judge(value, assessment, withRubric(nil), withReview(nil)).Weakening.Weakens {
			t.Fatal("a review cleared a repaired or removed check")
		}
	}
}

func TestRaisesToAHumanFloorAndNeverLowers(t *testing.T) {
	raised := judge(facts(), review(), withFloor(Medium))
	if raised.Judged != Low {
		t.Fatalf("judged %s", raised.Judged)
	}
	expectTier(t, raised, Medium)
	expectHas(t, raised.Reasons, "사람이 medium로 올렸습니다.")
	kept := judge(facts(func(f *cstore.TierFacts) { f.Lines = 101 }), review(), withFloor(Low))
	expectTier(t, kept, High)
	stopped := judge(facts(), review(), withFloor(High), withStopped("중단되었습니다."))
	expectTier(t, stopped, High)
	if !slices.Equal(stopped.Reasons, []string{"중단되었습니다.", "수동 처리가 필요합니다."}) {
		t.Fatalf("reasons %q", stopped.Reasons)
	}
}

func TestKeepsTheApprovalCountsFixed(t *testing.T) {
	got := []int{RequiredApprovals(Low), RequiredApprovals(Medium), RequiredApprovals(High)}
	if !slices.Equal(got, []int{0, 1, 2}) {
		t.Fatalf("approvals %v", got)
	}
}

func TestComparesAJudgmentWithTheConfirmedTier(t *testing.T) {
	judged := func(tier Tier) *cstore.PullTierJudgment {
		return &cstore.PullTierJudgment{Status: cstore.Judged, Judged: tier}
	}
	cases := []struct {
		judgment *cstore.PullTierJudgment
		expected Tier
		want     cstore.TierValidationRowOutcome
	}{
		{judged(Medium), Medium, cstore.Match},
		{judged(High), Low, cstore.Over},
		{judged(Low), Medium, cstore.Under},
		{&cstore.PullTierJudgment{Status: cstore.Judged, Judged: High, UnknownOnly: true}, High, cstore.TierValidationRowOutcomeUnknown},
		{&cstore.PullTierJudgment{Status: cstore.Stopped, Judged: High}, High, cstore.TierValidationRowOutcomeUnknown},
	}
	for _, c := range cases {
		if got := ValidationOutcome(c.judgment, c.expected); got != c.want {
			t.Fatalf("%+v against %s: %s, want %s", c.judgment, c.expected, got, c.want)
		}
	}
}

func TestShowsAMissingVerificationStrengthWithoutChangingTheTier(t *testing.T) {
	plain := judge(facts(), review())
	expectTier(t, plain, Low)
	if plain.VerificationStrength != nil {
		t.Fatalf("facts without a strength show %+v", plain.VerificationStrength)
	}
	for _, strength := range []cstore.VerificationStrength{
		{Kinds: []cstore.CheckKind{cstore.Other}, Missing: []cstore.VerificationGap{cstore.Static, cstore.VerificationGapTest}},
		{Kinds: []cstore.CheckKind{}, Missing: []cstore.VerificationGap{cstore.Static, cstore.VerificationGapTest}},
		{Kinds: []cstore.CheckKind{cstore.Type, cstore.CheckKindTest}, Missing: []cstore.VerificationGap{}},
	} {
		judged := judge(facts(func(f *cstore.TierFacts) { f.VerificationStrength = &strength }), review())
		if judged.VerificationStrength == nil || !reflect.DeepEqual(*judged.VerificationStrength, strength) {
			t.Fatalf("strength %+v, want %+v", judged.VerificationStrength, strength)
		}
		// A strength fixed before declarations were recorded is display only: the tier, the perspectives and
		// every reason are those of the same facts without it.
		judged.VerificationStrength = nil
		if !reflect.DeepEqual(judged, plain) {
			t.Fatalf("a strength of %v changed the judgment:\n%+v\nwant\n%+v", strength.Missing, judged, plain)
		}
	}
	// A medium judgment keeps its tier too.
	unexecuted := facts(func(f *cstore.TierFacts) { f.Behaviors.Unexecuted = []string{"s1"} })
	medium := judge(unexecuted, review())
	missing := cstore.VerificationStrength{Kinds: []cstore.CheckKind{}, Missing: []cstore.VerificationGap{cstore.Static, cstore.VerificationGapTest}}
	unexecuted.VerificationStrength = &missing
	if judged := judge(unexecuted, review()); judged.Tier != medium.Tier || judged.Tier == Low {
		t.Fatalf("tier %s, want %s", judged.Tier, medium.Tier)
	}
}

// strengthOf is the strength of checks declaring the kinds, a missing kind ("") declaring none, as the facts
// fix it.
func strengthOf(kinds ...string) *cstore.VerificationStrength {
	checks := make([]cstore.DevelopmentCheck, len(kinds))
	for i, kind := range kinds {
		checks[i] = cstore.DevelopmentCheck{Name: "check", Command: []string{"x"}}
		if kind != "" {
			declared := cstore.CheckKind(kind)
			checks[i].Kind = &declared
		}
	}
	strength := domain.VerificationStrength(checks)
	return &strength
}

func TestADeclaredKindKeepsAVerificationGapAboveLow(t *testing.T) {
	plain := judge(facts(), review())
	expectTier(t, plain, Low)
	for _, c := range []struct {
		name   string
		kinds  []string
		reason string
	}{
		{"lint only lacks a test", []string{"lint"}, "검사 종류를 선언한 프로젝트의 등록 검사에 테스트(test)가 없어 low가 아닙니다."},
		{"a test only lacks a static check", []string{"test", ""}, "검사 종류를 선언한 프로젝트의 등록 검사에 정적 검사(type 또는 lint)가 없어 low가 아닙니다."},
		// other is a declaration: the project has told Milo what its check is, and it is neither.
		{"an explicit other is a declaration", []string{"other"},
			"검사 종류를 선언한 프로젝트의 등록 검사에 정적 검사(type 또는 lint)와 테스트(test)가 없어 low가 아닙니다."},
	} {
		strength := strengthOf(c.kinds...)
		judged := judge(facts(func(f *cstore.TierFacts) { f.VerificationStrength = strength }), review())
		if judged.Tier == Low || judged.Perspectives.Verification.Tier != cstore.ImportanceMedium {
			t.Errorf("%s: tier %s, verification %s", c.name, judged.Tier, judged.Perspectives.Verification.Tier)
		}
		if !slices.Contains(judged.Perspectives.Verification.Reasons, c.reason) {
			t.Errorf("%s: reasons %v", c.name, judged.Perspectives.Verification.Reasons)
		}
		// Only the verification perspective moves.
		if !reflect.DeepEqual(judged.Perspectives.Business, plain.Perspectives.Business) ||
			!reflect.DeepEqual(judged.Perspectives.Complexity, plain.Perspectives.Complexity) ||
			!reflect.DeepEqual(judged.Perspectives.Novelty, plain.Perspectives.Novelty) {
			t.Errorf("%s: another perspective changed: %+v", c.name, judged.Perspectives)
		}
	}
	// A rubric validation case judges as a live judgment does.
	assumed := true
	validation := judge(facts(func(f *cstore.TierFacts) {
		f.Behaviors = cstore.TierFactsBehaviors{ScenarioIDS: []string{}, Assumed: &assumed}
		f.VerificationStrength = strengthOf("lint")
	}), review())
	if validation.Perspectives.Verification.Tier != cstore.ImportanceMedium {
		t.Errorf("a validation case: verification %s", validation.Perspectives.Verification.Tier)
	}
	// A perspective another rule already holds above low keeps that rule's reason and adds the gap.
	unexecuted := judge(facts(func(f *cstore.TierFacts) {
		f.Behaviors.Unexecuted = []string{"s1"}
		f.VerificationStrength = strengthOf("lint")
	}), review())
	if reasons := unexecuted.Perspectives.Verification.Reasons; unexecuted.Perspectives.Verification.Tier != cstore.ImportanceMedium ||
		len(reasons) < 2 || !strings.HasPrefix(reasons[0], "평가가 실행 근거 없이") {
		t.Errorf("an unexecuted scenario: %+v", unexecuted.Perspectives.Verification)
	}
	// A review that judges the perspective high keeps it high.
	high := judge(facts(func(f *cstore.TierFacts) { f.VerificationStrength = strengthOf("lint") }), review(func(r *cstore.PullReview) {
		for i := range r.Perspectives {
			if r.Perspectives[i].Perspective == cstore.Verification {
				r.Perspectives[i].Tier = cstore.ImportanceHigh
			}
		}
	}))
	if high.Perspectives.Verification.Tier != cstore.ImportanceHigh {
		t.Errorf("a high review: verification %s", high.Perspectives.Verification.Tier)
	}
}

func TestACompleteOrUndeclaredStrengthKeepsTheTier(t *testing.T) {
	plain := judge(facts(), review())
	expectTier(t, plain, Low)
	for _, c := range []struct {
		name  string
		kinds []string
	}{
		{"declared type and test", []string{"type", "test"}},
		{"declared lint and test with an undeclared check", []string{"lint", "test", ""}},
		{"no kind declared", []string{"", ""}},
		{"no checks", nil},
	} {
		strength := strengthOf(c.kinds...)
		judged := judge(facts(func(f *cstore.TierFacts) { f.VerificationStrength = strength }), review())
		if !reflect.DeepEqual(judged.VerificationStrength, strength) {
			t.Errorf("%s: shows %+v", c.name, judged.VerificationStrength)
		}
		judged.VerificationStrength = nil
		if !reflect.DeepEqual(judged, plain) {
			t.Errorf("%s changed the judgment:\n%+v\nwant\n%+v", c.name, judged, plain)
		}
	}
}
