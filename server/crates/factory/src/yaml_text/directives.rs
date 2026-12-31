//! The directives before the document.

use jsjson::{JsStr, JsString};

use crate::values::Refused;

const BYTE_ORDER_MARK: &[u8] = b"\xEF\xBB\xBF";

/// The text with its directives as libyaml takes them. libyaml refuses a `%YAML` version other than 1.1, a repeated
/// `%YAML` and an unknown directive, all of which are read with at most a warning. Each such line becomes a comment but
/// the first, which becomes `%YAML 1.1`, so that the document still needs its `---`.
///
/// Refused are a `%YAML` or `%TAG` with another number of parts, a version that is no number, and a document that
/// `%YAML 1.1` declares: its schema is not read here.
pub(super) fn readable(text: &JsStr) -> Result<JsString, Refused> {
    let mut lines: Vec<&[u8]> = text.as_bytes().split_inclusive(|byte| *byte == b'\n').collect();
    let mut placed = false;
    let mut declares_1_1 = false;
    for (index, line) in lines.iter_mut().enumerate() {
        let (mark, bare) = match line.strip_prefix(BYTE_ORDER_MARK) {
            Some(rest) if index == 0 => (true, rest),
            _ => (false, *line),
        };
        let bare = bare.strip_suffix(b"\n").unwrap_or(bare);
        if matches!(trim_start(bare).first(), None | Some(b'#')) {
            continue;
        }
        if bare[0] != b'%' {
            break;
        }
        let parts: Vec<&[u8]> = without_comment(bare).split(is_blank).filter(|part| !part.is_empty()).collect();
        match *parts {
            [b"%TAG", _, _] => continue,
            [b"%YAML", b"1.1"] => declares_1_1 = true,
            [b"%YAML", b"1.2"] => declares_1_1 = false,
            [b"%YAML", version] if is_version(version) => {}
            [b"%TAG" | b"%YAML", ..] => return Err(Refused),
            _ => {}
        }
        *line = match (mark, placed) {
            (true, _) => b"\xEF\xBB\xBF%YAML 1.1\n",
            (false, false) => b"%YAML 1.1\n",
            (false, true) => b"#\n",
        };
        placed = true;
    }
    if declares_1_1 {
        return Err(Refused);
    }
    if !placed {
        return Ok(text.into());
    }
    Ok(JsString::from_wtf8(&lines.concat()))
}

fn is_blank(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

fn trim_start(line: &[u8]) -> &[u8] {
    &line[line.iter().take_while(|byte| is_blank(byte)).count()..]
}

/// The line up to a comment that white space precedes.
fn without_comment(line: &[u8]) -> &[u8] {
    let comment = line.windows(2).position(|pair| is_blank(&pair[0]) && pair[1] == b'#');
    comment.map_or(line, |at| &line[..at])
}

/// Whether the text is digits, a point and digits.
fn is_version(text: &[u8]) -> bool {
    let mut numbers = text.split(|byte| *byte == b'.');
    let mut is_number =
        || numbers.next().is_some_and(|part| !part.is_empty() && part.iter().all(u8::is_ascii_digit));
    is_number() && is_number() && numbers.next().is_none()
}
