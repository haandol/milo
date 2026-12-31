//! Untrusted text in a tier comment.

use super::{MAX_LINE, plain};

#[test]
fn untrusted_text_opens_no_html_mentions_nobody_and_fakes_no_heading_on_one_bounded_line() {
    let text = plain(&format!("  a\n<b>  @c `#` {}", "é".repeat(400)));
    let line = text.to_str().unwrap();
    assert!(!line.contains(['<', '>', '\n']), "{line}");
    assert!(line.contains("@\u{200b}c") && line.contains(r"\`\#\`"), "{line}");
    assert!(text.length() == MAX_LINE && line.ends_with('…'), "{line}");
}
