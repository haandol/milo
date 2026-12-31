use jsjson::JsStr;
use regex::Regex;

/// The content of a character class of what JavaScript's `\s` matches: white space and line terminators.
pub const SPACE: &str =
    r"\t\n\v\f\r \x{a0}\x{1680}\x{2000}-\x{200a}\x{2028}\x{2029}\x{202f}\x{205f}\x{3000}\x{feff}";

/// What JavaScript's `.` matches without the dotAll flag: anything but a line terminator.
pub const DOT: &str = r"[^\n\r\x{2028}\x{2029}]";

/// A JavaScript regular expression of the u-less dialect, read by code points and run in linear time. A
/// case-insensitive expression matches its input with ASCII letters lowered, as JavaScript folds an ASCII pattern
/// without the unicode flag (no Kelvin sign or long s); offsets stay those of the input.
///
/// To match a [`JsStr`], match its [`JsStr::well_formed`] text: a lone surrogate reads there as one character of the
/// same size in bytes, so the offsets are offsets into the string too.
#[derive(Clone, Debug)]
pub struct Regexp {
    re: Regex,
    fold: bool,
}

/// One match: the offsets of the whole match and of each group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match<'t> {
    text: &'t str,
    groups: Vec<Option<(usize, usize)>>,
}

impl<'t> Match<'t> {
    pub fn start(&self) -> usize {
        self.span(0).map_or(0, |span| span.0)
    }

    pub fn end(&self) -> usize {
        self.span(0).map_or(0, |span| span.1)
    }

    /// The offsets of a group, 0 being the whole match; None for a group that took no part.
    pub fn span(&self, group: usize) -> Option<(usize, usize)> {
        self.groups.get(group).copied().flatten()
    }

    /// The text of a group; None for a group that took no part.
    pub fn get(&self, group: usize) -> Option<&'t str> {
        self.span(group).map(|(start, end)| &self.text[start..end])
    }

    /// The text of a group, empty for a group that took no part.
    pub fn text(&self, group: usize) -> &'t str {
        self.get(group).unwrap_or_default()
    }
}

/// Writes a JavaScript expression in the syntax of the regex crate: `\s`, `\S`, `\d`, `\w` and `\b` become
/// JavaScript's (ASCII digits and words, JavaScript's white space) and `.` stops at JavaScript's line terminators
/// unless `dot_all`. `lower` lowers literal ASCII letters. Lookahead and lookbehind pass through for an engine that
/// has them; backreferences are refused.
pub fn translate(source: &str, lower: bool, dot_all: bool) -> Result<String, String> {
    let fold = |c: char| if lower { c.to_ascii_lowercase() } else { c };
    let mut out = String::with_capacity(source.len() * 2);
    let mut class = false;
    let mut at = 0;
    while let Some(c) = source[at..].chars().next() {
        let rest = &source[at..];
        at += c.len_utf8();
        match c {
            '\\' => {
                let Some(next) = source[at..].chars().next() else { return Err("a trailing backslash".into()) };
                at += next.len_utf8();
                match (next, class) {
                    ('s', true) => out.push_str(SPACE),
                    ('s', false) => out.extend(["[", SPACE, "]"]),
                    ('S', false) => out.extend(["[^", SPACE, "]"]),
                    ('d', true) => out.push_str("0-9"),
                    ('d', false) => out.push_str("[0-9]"),
                    ('D', false) => out.push_str("[^0-9]"),
                    ('w', true) => out.push_str("0-9A-Za-z_"),
                    ('w', false) => out.push_str("[0-9A-Za-z_]"),
                    ('W', false) => out.push_str("[^0-9A-Za-z_]"),
                    ('b', false) => out.push_str(r"(?-u:\b)"),
                    ('S' | 'D' | 'W' | 'b' | 'B', _) => {
                        return Err(format!("\\{next} is written out by hand here"));
                    }
                    ('1'..='9' | 'k', _) => return Err("backreferences are written out by hand".into()),
                    ('t' | 'n' | 'v' | 'f' | 'r' | 'x', _) => out.extend(['\\', next]),
                    ('u', _) => out.push_str("\\u"),
                    ('/' | '<' | '>' | '\'' | '"' | '`' | '%' | '@' | ',' | ':' | ';' | '=' | '!', _) => {
                        out.push(next)
                    }
                    _ if next.is_ascii_punctuation() => out.extend(['\\', next]),
                    _ => return Err(format!("unknown escape \\{next}")),
                }
            }
            _ if class => match c {
                ']' => {
                    class = false;
                    out.push(']');
                }
                // The regex crate gives these a meaning inside a class that JavaScript does not.
                '[' | '&' | '~' => out.extend(['\\', c]),
                _ => out.push(fold(c)),
            },
            '[' if rest.starts_with(r"[\s\S]") => {
                at += r"\s\S]".len();
                out.push_str("(?s:.)");
            }
            '[' => {
                class = true;
                out.push('[');
                if source[at..].starts_with('^') {
                    at += 1;
                    out.push('^');
                }
            }
            '.' if dot_all => out.push_str("(?s:.)"),
            '.' => out.push_str(DOT),
            _ => out.push(fold(c)),
        }
    }
    Ok(out)
}

/// Compiles a pattern whose `\d`, `\w`, `\s` and `\b` are ASCII, as RE2's are; the regex crate's own also take the
/// other scripts' digits, letters and spaces. Everything else is the regex crate's syntax.
///
/// # Panics
/// When the pattern is not one, so it is for patterns the code states.
pub fn ascii_pattern(pattern: &str) -> Regex {
    let mut out = String::with_capacity(pattern.len() * 2);
    let mut class = false;
    let mut characters = pattern.chars().peekable();
    while let Some(c) = characters.next() {
        match c {
            '\\' => {
                let next = characters.next().unwrap_or('\\');
                match (next, class) {
                    ('d', true) => out.push_str("0-9"),
                    ('w', true) => out.push_str("0-9A-Za-z_"),
                    ('s', true) => out.push_str(r"\t\n\f\r "),
                    ('d', false) => out.push_str("[0-9]"),
                    ('D', false) => out.push_str("[^0-9]"),
                    ('w', false) => out.push_str("[0-9A-Za-z_]"),
                    ('W', false) => out.push_str("[^0-9A-Za-z_]"),
                    ('s', false) => out.push_str(r"[\t\n\f\r ]"),
                    ('S', false) => out.push_str(r"[^\t\n\f\r ]"),
                    ('b', false) => out.push_str(r"(?-u:\b)"),
                    ('D' | 'W' | 'S', true) | ('B', _) => panic!("\\{next} of {pattern} is written out by hand"),
                    _ => out.extend(['\\', next]),
                }
            }
            '[' if class && characters.peek() != Some(&':') => out.push_str(r"\["),
            '[' if !class => {
                class = true;
                out.push('[');
                if characters.next_if_eq(&'^').is_some() {
                    out.push('^');
                }
                if characters.next_if_eq(&']').is_some() {
                    out.push_str(r"\]");
                }
            }
            '[' => {
                // A named class such as [:alpha:].
                out.push('[');
                for c in characters.by_ref() {
                    out.push(c);
                    if c == ']' {
                        break;
                    }
                }
            }
            ']' => {
                class = false;
                out.push(']');
            }
            '&' | '~' if class => out.extend(['\\', c]),
            _ => out.push(c),
        }
    }
    Regex::new(&out).unwrap_or_else(|error| panic!("{pattern}: {error}"))
}

impl Regexp {
    /// The JavaScript expression with the flags `i` and `s`.
    ///
    /// # Panics
    /// When the expression is not one, or needs what this engine lacks (backreferences, lookaround, the m flag), so
    /// it is for expressions the code states; each expression that needs more is written out by hand.
    pub fn new(source: &str, flags: &str) -> Regexp {
        let known = flags.chars().all(|flag| matches!(flag, 'i' | 's' | 'g'));
        assert!(known, "{source}: the flags {flags} are matched by hand");
        let fold = flags.contains('i');
        let re = translate(source, fold, flags.contains('s'))
            .and_then(|pattern| Regex::new(&pattern).map_err(|error| error.to_string()))
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        Regexp { re, fold }
    }

    fn input<'t>(&self, text: &'t str) -> std::borrow::Cow<'t, str> {
        if self.fold && text.bytes().any(|byte| byte.is_ascii_uppercase()) {
            text.to_ascii_lowercase().into()
        } else {
            text.into()
        }
    }

    /// Whether the expression matches somewhere in the text.
    pub fn test(&self, text: &str) -> bool {
        self.re.is_match(&self.input(text))
    }

    /// The first match.
    pub fn exec<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        self.exec_at(text, 0)
    }

    /// The first match at or after a byte offset, as an expression with the g flag finds from its `lastIndex`.
    pub fn exec_at<'t>(&self, text: &'t str, from: usize) -> Option<Match<'t>> {
        let input = self.input(text);
        let found = self.re.captures_at(&input, from)?;
        Some(Match {
            text,
            groups: found.iter().map(|group| group.map(|group| (group.start(), group.end()))).collect(),
        })
    }

    /// Every match, as `String#matchAll` finds them.
    pub fn all<'t>(&self, text: &'t str) -> Vec<Match<'t>> {
        let input = self.input(text);
        let groups = |found: regex::Captures<'_>| {
            found.iter().map(|group| group.map(|group| (group.start(), group.end()))).collect()
        };
        self.re.captures_iter(&input).map(|found| Match { text, groups: groups(found) }).collect()
    }

    /// Replaces the first match with `with`, taken literally, as `String#replace` does without the g flag.
    pub fn replace_first(&self, text: &str, with: &str) -> String {
        match self.re.find(&self.input(text)) {
            Some(found) => [&text[..found.start()], with, &text[found.end()..]].concat(),
            None => text.to_owned(),
        }
    }

    /// Replaces every match with `with`, taken literally, as `String#replace` does with the g flag.
    pub fn replace_all(&self, text: &str, with: &str) -> String {
        self.replace_all_with(text, |_| with.to_owned())
    }

    /// Replaces every match with what `with` answers for it.
    pub fn replace_all_with(&self, text: &str, mut with: impl FnMut(&Match<'_>) -> String) -> String {
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for found in self.all(text) {
            out.push_str(&text[last..found.start()]);
            out.push_str(&with(&found));
            last = found.end();
        }
        out.push_str(&text[last..]);
        out
    }

    /// Splits the text around the matches, as `String#split` does with an expression that has no groups and never
    /// matches empty.
    pub fn split<'t>(&self, text: &'t str) -> Vec<&'t str> {
        let input = self.input(text);
        let mut parts = Vec::new();
        let mut last = 0;
        for found in self.re.find_iter(&input) {
            parts.push(&text[last..found.start()]);
            last = found.end();
        }
        parts.push(&text[last..]);
        parts
    }

    /// Whether the expression matches somewhere in a JavaScript string.
    pub fn test_js(&self, text: &JsStr) -> bool {
        self.test(&text.well_formed())
    }
}
