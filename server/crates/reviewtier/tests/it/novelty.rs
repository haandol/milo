use cstore::Importance::{self, High, Low, Medium, Unknown};
use cstore::ReviewPerspective::{Complexity, Novelty};
use cstore::{
    PullTierJudgment, TierFacts, TierFactsAddedTests, TierFactsSimilarRejected, TierFactsSimilarUnchecked,
    TierFactsSimilarUnit, TierFactsSimilarUnitStatus, TierValidationRowOutcome,
};
use reviewtier::{Tier, validation_outcome};

use crate::support::*;

/// A change of code whose one boundary is covered by a citation.
fn cited(change: impl FnOnce(&mut TierFacts)) -> TierFacts {
    facts_with(|facts| {
        facts.paths = texts(&["src/orders.ts"]);
        facts.similar = covered("src/list.ts");
        change(facts);
    })
}

fn reasons(judgment: &PullTierJudgment) -> &[String] {
    &judgment.perspectives.novelty.reasons
}

#[test]
fn an_unconfirmed_dependency_is_unknown_novelty_and_high() {
    // Manifests the control service cannot compare, code that brings in external code, registered declaration
    // formats, changed sources of a dependency, submodules, nested lists and Gradle declarations.
    for paths in [
        &["packages/app/pubspec.yaml"][..],
        &["deno.json"],
        &["Package.swift"],
        &["build.sbt"],
        &["mix.exs"],
        &["app.gemspec"],
        &["setup.cfg"],
        &["requirements.in"],
        &["environment.yml"],
        &["vcpkg.json"],
        &["charts/app/Chart.yaml"],
        &["CMakeLists.txt"],
        &["meson.build"],
        &["BUILD.bazel"],
        &["jsr.json"],
        &["App.podspec"],
        &["build.zig.zon"],
        &["src/orders.ts"],
        &["public/index.html"],
        &["scripts/report.py"],
        &[".config/dotnet-tools.json"],
        &["requirements.txt"],
        &["requirements/prod.txt"],
        &["tools.in"],
        &["package.json"],
        &["composer.json"],
        &["go.mod"],
        &[".gitmodules", "vendor/payments-sdk"],
        &["vendor/payments-sdk"],
        &["deps/shared/core.list"],
        &["gradle/dependencies.gradle"],
        &["catalogs/app.toml"],
        &["buildSrc/src/main/kotlin/Deps.kt"],
    ] {
        let judged = judge(cited(|facts| facts.dependencies.unknown = texts(paths)), review_outside_lane());
        assert_perspective(&judged, Novelty, Unknown);
        assert_mentions(reasons(&judged), &paths.join(", "));
        assert_tier(&judged, Tier::High);
    }
}

#[test]
fn an_added_dependency_or_a_new_package_path_is_high() {
    for name in ["left-pad", "requests", "flask-login", "ruff", "urllib3", "idna"] {
        let added = |facts: &mut TierFacts| facts.dependencies.added = texts(&[name]);
        for judged in [judge(facts_with(added), review()), judge(cited(added), review_outside_lane())] {
            assert_perspective(&judged, Novelty, High);
            assert_mentions(reasons(&judged), &format!("새 외부 의존성: {name}"));
            assert_tier(&judged, Tier::High);
        }
    }
    let judged = judge(facts_with(|facts| facts.new_paths = texts(&["packages/b"])), review());
    assert_perspective(&judged, Novelty, High);
    assert_tier(&judged, Tier::High);
}

#[test]
fn a_new_dependency_the_review_reports_is_high() {
    let reported =
        judge(cited(|_| {}), review_with(|review| (review.fast_lane, review.new_dependency) = (None, Some(true))));
    assert_perspective(&reported, Novelty, High);
    assert_holds(reasons(&reported), "리뷰가 새 외부 의존성을 지적했습니다.");
    assert_tier(&reported, Tier::High);
    // Also for a change the fast lane would otherwise take as low.
    assert_perspective(&judge(facts(), review()), Novelty, Low);
    let laned = judge(facts(), review_with(|review| review.new_dependency = Some(true)));
    assert_perspective(&laned, Novelty, High);
    assert_tier(&laned, Tier::High);
}

#[test]
fn the_citation_decides_when_the_review_reports_no_dependency_or_cannot_tell() {
    for reported in [Some(false), None] {
        let judged = judge(
            cited(|_| {}),
            review_with(|review| (review.fast_lane, review.new_dependency) = (None, reported)),
        );
        assert_perspective(&judged, Novelty, Medium);
        assert_tier(&judged, Tier::Medium);
    }
}

#[test]
fn novelty_is_high_without_a_verified_citation() {
    for rejected in [
        None,
        Some("기준 커밋에 없는 위치입니다."),
        Some("기준 커밋의 파일에 없는 행 범위입니다."),
        Some("변경 파일과 다른 업무 경계·패키지의 위치입니다."),
    ] {
        let judged = judge(
            facts_with(|facts| {
                facts.paths = texts(&["packages/orders/src/lookup.ts"]);
                facts.similar.units = vec![unit("packages/orders", TierFactsSimilarUnitStatus::Missing)];
                facts.similar.rejected = rejected
                    .map(|reason| TierFactsSimilarRejected {
                        path: "packages/x.ts".to_owned(),
                        reason: reason.to_owned(),
                    })
                    .into_iter()
                    .collect();
            }),
            review_outside_lane(),
        );
        assert_perspective(&judged, Novelty, High);
        assert_mentions(reasons(&judged), "확인된 유사 구현이 없습니다");
        if let Some(reason) = rejected {
            assert_holds(reasons(&judged), &format!("packages/x.ts: {reason}"));
        }
        assert_tier(&judged, Tier::High);
    }
}

#[test]
fn every_unit_the_change_touches_needs_a_verified_citation() {
    use TierFactsSimilarUnitStatus::{Missing, Verified};
    let cases: [(&[(&str, TierFactsSimilarUnitStatus)], Importance, Tier, &str); 6] = [
        (
            &[("packages/orders", Verified), ("packages/billing", Missing)],
            High,
            Tier::High,
            "확인된 유사 구현이 없는 단위가 있습니다: packages/billing",
        ),
        (
            &[("src/Orders", Verified), ("src/Billing", Missing)],
            High,
            Tier::High,
            "확인된 유사 구현이 없는 단위가 있습니다: src/Billing",
        ),
        (&[("packages/orders", Verified), ("packages/billing", Verified)], Medium, Tier::Medium, ""),
        (&[("업무 경계 orders", Verified), ("업무 경계 billing", Missing)], High, Tier::High, ""),
        (&[("업무 경계 orders", Verified), ("src/notes.ts", Missing)], High, Tier::High, ""),
        (&[("packages/orders", Verified)], Medium, Tier::Medium, ""),
    ];
    for (units, novelty, tier, reason) in cases {
        let judged = judge(
            facts_with(|facts| {
                facts.paths = texts(&["packages/orders/src/lookup.ts"]);
                facts.similar = covered("packages/orders/src/list.ts");
                facts.similar.units = units.iter().map(|(name, status)| unit(name, *status)).collect();
            }),
            review_outside_lane(),
        );
        assert_perspective(&judged, Novelty, novelty);
        assert_tier(&judged, tier);
        assert_eq!(judged.fast_lane, None);
        assert_mentions(reasons(&judged), reason);
    }
    // A project the base lacks is a new package path, whatever is cited.
    let created = judge(
        facts_with(|facts| {
            facts.new_paths = texts(&["src/Shipping"]);
            facts.similar = covered("src/Orders/List.cs");
        }),
        review_outside_lane(),
    );
    assert_perspective(&created, Novelty, High);
    assert_tier(&created, Tier::High);
}

#[test]
fn a_cited_location_that_could_not_be_read_leaves_novelty_unknown() {
    let large = "packages/orders/src/catalog.ts";
    let mut facts = facts_with(|facts| {
        facts.paths = texts(&["packages/orders/src/lookup.ts"]);
        facts.similar.unchecked = vec![TierFactsSimilarUnchecked {
            path: large.to_owned(),
            reason: "파일 크기가 개별 분석 한도를 초과합니다.".to_owned(),
        }];
        facts.similar.units = vec![unit("packages/orders", TierFactsSimilarUnitStatus::Unchecked)];
    });
    let judged = judge(facts.clone(), review_outside_lane());
    assert_perspective(&judged, Novelty, Unknown);
    assert_mentions(reasons(&judged), &format!("인용 위치를 확인하지 못했습니다: {large}"));
    assert_tier(&judged, Tier::High);
    assert!(judged.unknown_only);
    assert_eq!(validation_outcome(&judged, Tier::Medium), TierValidationRowOutcome::Unknown);
    // A readable citation of the same unit still verifies it.
    facts.similar.verified = vec![location("packages/orders/src/list.ts")];
    facts.similar.units = vec![unit("packages/orders", TierFactsSimilarUnitStatus::Verified)];
    assert_perspective(&judge(facts, review_outside_lane()), Novelty, Medium);
}

#[test]
fn a_changed_file_whose_unit_cannot_be_determined_leaves_novelty_unknown() {
    let stray = "packages/orders/src/stray.ts";
    let units: Vec<TierFactsSimilarUnit> = vec![
        unit("packages/orders", TierFactsSimilarUnitStatus::Verified),
        unit(stray, TierFactsSimilarUnitStatus::Undetermined),
    ];
    let judged = judge(
        facts_with(|facts| {
            facts.similar = covered("packages/orders/src/list.ts");
            facts.similar.units = units;
        }),
        review_outside_lane(),
    );
    assert_perspective(&judged, Novelty, Unknown);
    assert_mentions(reasons(&judged), &format!("패키지·서비스 단위를 정하지 못한 변경 파일: {stray}"));
    assert_tier(&judged, Tier::High);
}

#[test]
fn a_change_type_claim_is_low_only_inside_the_checkable_lane_conditions() {
    let uncited = judge(facts_with(|facts| facts.paths = texts(&["src/new-feature.ts"])), review());
    assert_perspective(&uncited, Novelty, High);
    assert_mentions(reasons(&uncited), "변경 유형 일치 주장을 받지 않습니다");
    assert_tier(&uncited, Tier::High);

    let cited = judge(
        facts_with(|facts| {
            facts.paths = texts(&["src/new-feature.ts"]);
            facts.similar = covered("docs/a.md");
        }),
        review(),
    );
    assert_perspective(&cited, Novelty, Medium);
    assert_mentions(reasons(&cited), "변경 유형 일치 주장을 받지 않습니다");
    assert_tier(&cited, Tier::Medium);

    for outside in [
        facts_with(|facts| facts.paths = texts(&["docs/adr/0001.md"])),
        facts_with(|facts| facts.lines = 11.0),
        facts_with(|facts| facts.files = 3.0),
    ] {
        assert_perspective(&judge(outside, review()), Novelty, High);
    }

    // A claim without evidence for the novelty judgment is no confirmation either.
    let unsupported = review_with(|review| {
        for item in review.perspectives.iter_mut().filter(|item| item.perspective == Novelty) {
            item.evidence.clear();
        }
    });
    assert_perspective(&judge(facts(), unsupported), Novelty, High);

    let inside = judge(facts(), review());
    assert_eq!(inside.perspectives.novelty.conditions, ["바로 머지 범주 변경 유형 일치: docs"]);
    assert_perspective(&inside, Novelty, Low);
    assert_tier(&inside, Tier::Low);
}

#[test]
fn a_test_file_the_change_adds_is_measured_by_neither_the_lane_nor_the_size_bounds() {
    let mut tested = facts_with(|facts| {
        (facts.lines, facts.files) = (42.0, 3.0);
        facts.paths = texts(&["docs/guide.md", "tests/guide.test.js", "tests/guide-more.test.js"]);
        facts.added_tests = Some(TierFactsAddedTests {
            paths: texts(&["tests/guide.test.js", "tests/guide-more.test.js"]),
            lines: 40.0,
        });
    });
    let judged = judge(tested.clone(), review());
    assert_tier(&judged, Tier::Low);
    assert_mentions(&judged.perspectives.complexity.conditions, "새 테스트 파일 2개(40행)");

    tested.added_tests = Some(TierFactsAddedTests::default());
    let counted = judge(tested, review());
    assert_perspective(&counted, Novelty, High);
    assert_perspective(&counted, Complexity, Medium);

    // A path the lane excludes keeps it out, also when it is an added test.
    let excluded = facts_with(|facts| {
        (facts.lines, facts.files) = (3.0, 2.0);
        facts.paths = texts(&["docs/guide.md", "docs/adr/guide.test.md"]);
        facts.added_tests = Some(TierFactsAddedTests { paths: texts(&["docs/adr/guide.test.md"]), lines: 1.0 });
    });
    assert_perspective(&judge(excluded, review()), Novelty, High);
}
