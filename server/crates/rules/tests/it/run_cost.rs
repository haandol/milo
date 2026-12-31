use cstore::{
    CostPrices, Decision, DecisionScope, DecisionScopeOwner, DecisionScopeOwnerMode, DecisionStatus, Run, RunKind,
    RunStatus, Usage,
};
use rules::run_cost::*;

const PRICES: Prices = Prices {
    input_per_million: Some(2.0),
    cached_input_per_million: Some(0.5),
    output_per_million: Some(8.0),
    runtime_per_hour: Some(0.36),
};

fn run() -> Run {
    Run::new(RunKind::Change, RunStatus::Running)
}

#[track_caller]
fn assert_near(usd: f64, expected: f64) {
    assert!((usd - expected).abs() < 1e-12, "{usd} USD, expected {expected}");
}

#[test]
fn an_estimate_prices_the_tokens_and_the_active_time() {
    let usage = Usage {
        input_tokens: 1_000_000.0,
        cached_input_tokens: Some(400_000.0),
        output_tokens: 250_000.0,
        ..Default::default()
    };
    let used = Run { active_ms: 1_800_000.0, usage: Some(usage), ..run() };
    let cost = estimate(&used, PRICES, 1000.0).expect("complete prices");
    // 0.6M × 2 + 0.4M × 0.5 + 0.25M × 8 = 1.2 + 0.2 + 2 = 3.4; half an hour × 0.36 = 0.18.
    assert_near(cost.usd, 3.58);
    assert_eq!(cost.at, 1000.0);
    let prices = CostPrices {
        input_per_million: 2.0,
        cached_input_per_million: 0.5,
        output_per_million: 8.0,
        runtime_per_hour: 0.36,
    };
    assert_eq!(cost.prices, prices);

    // Live active time counts up to the end, as the end records it.
    let live = Run { active_since: Some(400.0), ..run() };
    assert_near(estimate(&live, PRICES, 3_600_400.0).expect("complete prices").usd, 0.36);
    // No usage is no tokens; time is still priced.
    let unused = Run { active_ms: 3_600_000.0, ..run() };
    assert_near(estimate(&unused, PRICES, 0.0).expect("complete prices").usd, 0.36);
}

#[test]
fn there_is_no_estimate_without_all_four_prices() {
    let incomplete = [
        Prices { input_per_million: None, ..PRICES },
        Prices { cached_input_per_million: None, ..PRICES },
        Prices { output_per_million: None, ..PRICES },
        Prices { runtime_per_hour: None, ..PRICES },
        Prices::default(),
    ];
    for prices in incomplete {
        assert_eq!(prices.complete(), None);
        assert_eq!(estimate(&run(), prices, 0.0), None, "{prices:?}");
    }
}

#[test]
fn cached_input_is_never_more_than_the_input() {
    let usage =
        Usage { input_tokens: 5.0, cached_input_tokens: Some(9.0), output_tokens: 2.0, ..Default::default() };
    let counted = tokens(&Run { usage: Some(usage), ..run() });
    assert_eq!(counted, Tokens { input: 5.0, cached: 5.0, output: 2.0 });
}

#[test]
fn a_price_is_empty_or_a_non_negative_decimal() {
    let read = [("", None), ("0", Some(0.0)), ("12.5", Some(12.5)), ("0.000000001", Some(1e-9))];
    for (text, price) in read {
        assert_eq!(parse_price(text), Ok(price), "{text:?}");
    }
    for text in ["-1", "+1", "1e2", "1.", ".1", "NaN", "1 ", "1,0", "1234567890", "1\n", "１"] {
        assert_eq!(parse_price(text), Err(InvalidPrice), "{text:?}");
    }
}

fn decision(status: DecisionStatus, path: &str) -> Decision {
    let owner =
        DecisionScopeOwner { path: path.to_owned(), ..DecisionScopeOwner::new(DecisionScopeOwnerMode::New) };
    Decision { scope: Some(DecisionScope::new(owner)), ..Decision::new(status) }
}

#[test]
fn owner_paths_are_the_plain_paths_of_approved_decisions_each_once_sorted_and_bounded() {
    let approved = |path: &str| decision(DecisionStatus::Approved, path);
    let decisions = [
        approved("docs/adr/orders/0001-order.md"),
        approved("docs/adr/orders/0001-order.md"),
        approved("docs/adr/billing/0001-billing.md"),
        decision(DecisionStatus::Proposed, "docs/adr/draft/0001-draft.md"),
        approved("docs/adr/../secret.md"),
        approved("docs/adr/주문 상태.md"),
        Decision::new(DecisionStatus::Approved),
    ];
    assert_eq!(owner_paths(&decisions), ["docs/adr/billing/0001-billing.md", "docs/adr/orders/0001-order.md"]);

    let many: Vec<Decision> = ('a'..='o').map(|name| approved(&format!("docs/adr/a/{name}.md"))).collect();
    assert_eq!(owner_paths(&many).len(), OWNER_PATHS_MAX);
}

#[test]
fn a_plain_path_has_no_empty_or_relative_segment_and_at_most_256_characters() {
    let longest = "a".repeat(256);
    for path in ["MILO.md", ".github/work_flows/ci-1.yml", "...", &longest] {
        assert!(plain_path(path), "{path:?} is refused");
    }
    let longer = "a".repeat(257);
    for path in ["", "/a", "a/", "a//b", ".", "a/./b", "../a", "a/..", "a b", "a\n", "é", &longer] {
        assert!(!plain_path(path), "{path:?} is plain");
    }
}
