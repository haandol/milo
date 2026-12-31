//! How the rules read text: white space and line ends are JavaScript's.

use std::sync::LazyLock;

use js::Regexp;

/// A run of white space.
pub(crate) static SPACES: LazyLock<Regexp> = LazyLock::new(|| Regexp::new(r"\s+", ""));

pub(crate) fn is_space(character: char) -> bool {
    jsjson::is_space(u32::from(character))
}

/// Whether the character ends a line to a regular expression's `^`, `$` and `.`.
pub(crate) fn is_line_terminator(character: char) -> bool {
    matches!(character, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

pub(crate) fn trim(text: &str) -> &str {
    text.trim_matches(is_space)
}

/// The text's lines, which end at `\n` or `\r\n`. A text that ends with a line end has an empty last line.
pub(crate) fn lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    if let Some((_, ended)) = lines.split_last_mut() {
        for line in ended {
            *line = line.strip_suffix('\r').unwrap_or(line);
        }
    }
    lines
}
