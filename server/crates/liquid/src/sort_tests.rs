use super::tim_sort;

/// Items of few distinct keys, each with its place, so that a sort that is not stable shows.
fn items(length: usize, keys: u64) -> Vec<(u64, usize)> {
    let mut state = length as u64;
    let mut next = || {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % keys
    };
    (0..length).map(|place| (next(), place)).collect()
}

#[test]
fn a_consistent_order_sorts_stably_at_every_length() {
    for length in (0..200).chain([1_000, 4_097]) {
        for keys in [1, 3, 1_000] {
            let mut sorted = items(length, keys);
            let mut expected = sorted.clone();
            expected.sort_by_key(|(key, _)| *key);
            tim_sort(&mut sorted, |(a, _), (b, _)| a < b);
            assert_eq!(sorted, expected, "{length} {keys}");
        }
    }
}

#[test]
fn a_descending_run_is_reversed_and_a_level_one_is_not() {
    let mut descending: Vec<(i32, usize)> = (0..100).rev().zip(0..).collect();
    tim_sort(&mut descending, |(a, _), (b, _)| a < b);
    assert!(descending.is_sorted_by_key(|(key, _)| *key));
    let mut level: Vec<(i32, usize)> = (0..100).map(|place| (0, place)).collect();
    tim_sort(&mut level, |(a, _), (b, _)| a < b);
    assert!(level.is_sorted_by_key(|(_, place)| *place));
}

/// An order in which nothing is less keeps the items; one in which everything is less than what stands before it
/// never ends in a loop or a panic.
#[test]
fn an_inconsistent_order_still_ends_with_the_same_items() {
    for length in [5, 40, 500] {
        for less in
            [|_: &(u64, usize), _: &(u64, usize)| true, |a: &(u64, usize), b: &(u64, usize)| (a.0 + b.0) % 3 == 1]
        {
            let given = items(length, 1_000);
            let mut sorted = given.clone();
            tim_sort(&mut sorted, less);
            sorted.sort_by_key(|(_, place)| *place);
            assert_eq!(sorted, given);
        }
    }
}
