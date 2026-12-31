use super::{find, find_last, split};

/// Every text of these letters up to a length.
fn texts(letters: &[u16], length: usize) -> Vec<Vec<u16>> {
    let mut texts = vec![vec![]];
    let mut last = texts.clone();
    for _ in 0..length {
        last = last.iter().flat_map(|text| letters.iter().map(|letter| [&text[..], &[*letter]].concat())).collect();
        texts.extend(last.clone());
    }
    texts
}

#[test]
fn a_pattern_is_found_where_it_first_and_last_stands() {
    let patterns = texts(&[1, 2], 4);
    for text in texts(&[1, 2], 7) {
        for pattern in &patterns {
            let is_at = |at: &usize| text[*at..].starts_with(pattern);
            assert_eq!(find(&text, pattern), (0..=text.len()).find(is_at), "{pattern:?} in {text:?}");
            assert_eq!(find_last(&text, pattern), (0..=text.len()).rfind(is_at), "{pattern:?} in {text:?}");
        }
    }
}

#[test]
fn a_text_is_split_at_what_does_not_overlap() {
    for (text, separator, parts) in [
        ("aabaaab", "aab", &["", "a", ""][..]),
        ("aaaaa", "aa", &["", "", "a"]),
        ("ab", "abc", &["ab"]),
        ("", "a", &[""]),
        ("ab", "", &["a", "b"]),
    ] {
        assert_eq!(split(text.as_ref(), separator.as_ref()), parts, "{text} by {separator}");
    }
}
