//! Repeated values of a list.

use std::collections::HashSet;
use std::hash::Hash;

/// Whether some value occurs more than once.
pub(crate) fn repeats<T: Eq + Hash>(values: impl IntoIterator<Item = T>) -> bool {
    let mut seen = HashSet::new();
    !values.into_iter().all(|value| seen.insert(value))
}

/// The texts without repeats, in their first order.
pub(crate) fn distinct(texts: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    texts.into_iter().filter(|text| seen.insert(text.clone())).collect()
}
