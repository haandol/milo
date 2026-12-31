use domain::*;

#[test]
fn a_setting_is_valid_exactly_inside_its_bounds() {
    let cases = [
        (FACTORY_TURNS, [20, 1, 50]),
        (FACTORY_STALL_MS, [300_000, 60_000, 1_800_000]),
        (FACTORY_READ_TIMEOUT_MS, [5_000, 1_000, 60_000]),
        (FACTORY_HOOK_TIMEOUT_MS, [60_000, 1_000, 600_000]),
        (FACTORY_RETRY_BACKOFF_MS, [300_000, 10_000, 3_600_000]),
        (UI_TEST_SEED_SECONDS, [60, 1, 300]),
        (CHECK_TIMEOUT_MS, [900_000, 1_000, 3_600_000]),
    ];
    for (bounds, [default, min, max]) in cases {
        assert_eq!(bounds, Bounds { default, min, max });
        assert!([min, max, default].into_iter().all(|value| bounds.within(value)));
        assert!(!bounds.within(min - 1) && !bounds.within(max + 1));
    }
}

#[test]
fn the_service_keeps_its_limits() {
    assert_eq!((FACTORY_MAX_ACTIVE_MINUTES, TERMINATION_GRACE_MS, REPLAN_LIMIT), (480, 30_000, 3));
    assert_eq!(
        (DEFAULT_LIMITS.active_ms, DEFAULT_LIMITS.rounds, DEFAULT_LIMITS.tokens),
        (14_400_000.0, 20.0, None)
    );
    assert_eq!((DEFAULT_TOKEN_LIMIT, MAX_TOKEN_LIMIT, RETRY_BASE_MS), (40_000_000, 200_000_000, 10_000));
    assert_eq!((UI_TEST_ACCOUNTS_MAX, UI_TEST_FIXTURE_MAX), (5, 200));
    assert_eq!((EVALUATION_DIRECTORY, FACTORY_PATH), (".milo-evaluation/", "MILO.md"));
    assert_eq!(RUNTIME_PHASES.map(|phase| phase.as_str()), ["planning", "modifying", "checking", "evaluating"]);
}
