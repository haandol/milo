//! Comments and their lines. A line ends where JavaScript's `$` matches: at a line feed, a carriage return, U+2028 or
//! U+2029.

const LINE_ENDS: [char; 4] = ['\n', '\r', '\u{2028}', '\u{2029}'];

/// The lines of a text, each with the character that ends it.
pub(crate) fn lines(text: &str) -> impl Iterator<Item = (&str, &str)> {
    text.split_inclusive(LINE_ENDS).map(|line| line.split_at(line.trim_end_matches(LINE_ENDS).len()))
}

/// The comment with its `#`, of which an empty line has none and a line of one space only that.
pub(crate) fn print(comment: &str) -> String {
    let mut printed = String::with_capacity(comment.len() + 1);
    for (line, end) in lines(comment) {
        if !line.is_empty() {
            printed.push('#');
        }
        if line != " " {
            printed.push_str(line);
        }
        printed.push_str(end);
    }
    printed
}

/// A printed comment with its lines indented. One of line breaks alone loses the first of them.
pub(crate) fn indented(printed: &str, indent: usize) -> String {
    if let Some(rest) = printed.strip_prefix('\n').filter(|rest| rest.bytes().all(|byte| byte == b'\n')) {
        return rest.into();
    }
    let mut text = String::with_capacity(printed.len() + indent);
    for (line, end) in lines(printed) {
        if line.bytes().any(|byte| byte != b' ') {
            push_spaces(&mut text, indent);
        }
        text.push_str(line);
        text.push_str(end);
    }
    text
}

/// Appends a comment behind what is printed: on its line when it is one line, and below it otherwise.
pub(crate) fn append(text: &mut String, comment: &str, indent: usize) {
    let printed = print(comment);
    if text.ends_with('\n') {
        text.push_str(&indented(&printed, indent));
    } else if printed.contains('\n') {
        text.push('\n');
        text.push_str(&indented(&printed, indent));
    } else {
        if !text.ends_with(' ') {
            text.push(' ');
        }
        text.push_str(&printed);
    }
}

pub(crate) fn push_spaces(text: &mut String, count: usize) {
    text.extend(std::iter::repeat_n(' ', count));
}
