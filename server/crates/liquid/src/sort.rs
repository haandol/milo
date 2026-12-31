//! `Array#sort` as V8 does it.

/// Sorts stably as V8's `Array#sort` does. Fewer than 8 elements are one binary insertion sort; more are split into
/// natural runs (a descending one reversed), each extended by binary insertion to the least run length, and merged.
/// Below 64 elements this is exactly V8's order, so even a comparison that contradicts itself orders them the same;
/// longer lists merge stably without V8's galloping, which orders them the same whenever the comparison is
/// consistent.
pub fn tim_sort<T: Clone>(items: &mut [T], mut less: impl FnMut(&T, &T) -> bool) {
    if items.len() < 8 {
        return insertion_sort(items, 1, &mut less);
    }
    let least = least_run(items.len());
    let mut runs = Vec::new();
    let mut start = 0;
    while start < items.len() {
        let rest = &mut items[start..];
        let mut length = make_run(rest, &mut less);
        if length < least {
            let forced = least.min(rest.len());
            insertion_sort(&mut rest[..forced], length, &mut less);
            length = forced;
        }
        runs.push(length);
        start += length;
    }
    while runs.len() > 1 {
        let mut start = 0;
        runs = runs
            .chunks(2)
            .map(|pair| {
                let length = pair.iter().sum();
                if pair.len() == 2 {
                    merge(&mut items[start..start + length], pair[0], &mut less);
                }
                start += length;
                length
            })
            .collect();
    }
}

fn least_run(mut length: usize) -> usize {
    let mut odd = 0;
    while length >= 64 {
        odd |= length & 1;
        length >>= 1;
    }
    length + odd
}

/// The length of the run the items begin with, which is ascending when this returns.
fn make_run<T>(items: &mut [T], less: &mut impl FnMut(&T, &T) -> bool) -> usize {
    if items.len() < 2 {
        return items.len();
    }
    let descending = less(&items[1], &items[0]);
    let mut length = 2;
    while length < items.len() && less(&items[length], &items[length - 1]) == descending {
        length += 1;
    }
    if descending {
        items[..length].reverse();
    }
    length
}

/// Inserts every item from `sorted` on into the sorted items before it.
fn insertion_sort<T>(items: &mut [T], sorted: usize, less: &mut impl FnMut(&T, &T) -> bool) {
    for at in sorted..items.len() {
        let (mut left, mut right) = (0, at);
        while left < right {
            let middle = left + (right - left) / 2;
            if less(&items[at], &items[middle]) {
                right = middle;
            } else {
                left = middle + 1;
            }
        }
        items[left..=at].rotate_right(1);
    }
}

/// Merges the sorted items before `middle` with the sorted ones from it on.
fn merge<T: Clone>(items: &mut [T], middle: usize, less: &mut impl FnMut(&T, &T) -> bool) {
    let left = items[..middle].to_vec();
    let right = items[middle..].to_vec();
    let (mut left, mut right) = (left.into_iter().peekable(), right.into_iter().peekable());
    for place in items {
        let next = match (left.peek(), right.peek()) {
            (Some(l), Some(r)) if less(r, l) => right.next(),
            (Some(_), _) => left.next(),
            (None, _) => right.next(),
        };
        if let Some(item) = next {
            *place = item;
        }
    }
}

#[cfg(test)]
#[path = "sort_tests.rs"]
mod sort_tests;
