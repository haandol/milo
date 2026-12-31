//! What is hidden from the YAML parser because libyaml refuses it or reads it otherwise:
//!
//! - characters that are ordinary content here (controls, a carriage return that ends no line, lone surrogates, NEL, the
//!   Unicode line and paragraph separators, a byte order mark that does not begin the text, the non-characters U+FFFE and
//!   U+FFFF) become a private-use character each;
//! - the escapes `\/` and `\u` of a surrogate, which a double-quoted scalar may hold, become a `\U` escape of a
//!   private-use character each; an escaped backslash is left as it is;
//! - names of anchors that libyaml does not take become names it takes, when a text is repaired.
//!
//! The private-use plane is one the text does not use, and every value read is mapped back.

use std::borrow::Cow;
use std::ops::RangeInclusive;

use indexmap::IndexSet;
use jsjson::{JsStr, JsString, from_utf16};

use crate::values::Refused;

/// The first characters of the planes of private-use characters.
const PLANES: [u32; 2] = [0x10_0000, 0xF_0000];

/// Where in the plane the placeholders of escapes start: between the hidden separators and the hidden surrogates, where
/// there is room for all 13,553 escapes there are, each surrogate's in every mix of small and capital letters.
const ESCAPES: u32 = 0x3000;

const SURROGATES: RangeInclusive<u32> = 0xD800..=0xDFFF;

const BYTE_ORDER_MARK: &str = "\u{FEFF}";

#[derive(Default)]
pub(super) struct Placeholders {
    /// The first character of the plane, when something is hidden in it.
    plane: Option<u32>,
    escapes: IndexSet<Escape>,
    /// What stands for the names of anchors: this, the place among the names, and a `z`.
    name_prefix: String,
    names: IndexSet<String>,
}

/// An escape libyaml refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Escape {
    /// `\/`
    Slash,
    /// `\u` and the four digits as they are written.
    Surrogate([u8; 4]),
}

impl Escape {
    /// The escape that begins at the start of the bytes.
    fn at_start(bytes: &[u8]) -> Option<Escape> {
        match *bytes {
            [b'\\', b'/', ..] => Some(Escape::Slash),
            [b'\\', b'u', a, b, c, d, ..] => {
                let escape = Escape::Surrogate([a, b, c, d]);
                escape.unit().is_some_and(|unit| SURROGATES.contains(&u32::from(unit))).then_some(escape)
            }
            _ => None,
        }
    }

    fn len(self) -> usize {
        match self {
            Escape::Slash => 2,
            Escape::Surrogate(_) => 6,
        }
    }

    /// The UTF-16 code unit it means; None when its digits are none.
    fn unit(self) -> Option<u16> {
        match self {
            Escape::Slash => Some(u16::from(b'/')),
            Escape::Surrogate(digits) => digits.iter().try_fold(0, |unit, digit| {
                let digit = char::from(*digit).to_digit(16)?;
                Some(unit << 4 | digit as u16)
            }),
        }
    }

    /// The escape as it is written.
    fn text(self) -> String {
        match self {
            Escape::Slash => r"\/".to_owned(),
            Escape::Surrogate(digits) => [r"\u", &String::from_utf8_lossy(&digits)].concat(),
        }
    }
}

/// A piece of a text that may need a placeholder.
enum Piece {
    EscapedBackslash,
    Escape(Escape),
    Character(u32),
}

fn pieces(text: &JsStr) -> impl Iterator<Item = Piece> {
    let bytes = text.as_bytes();
    let mut points = text.code_points();
    std::iter::from_fn(move || {
        let rest = &bytes[points.offset()..];
        if rest.starts_with(br"\\") {
            points.nth(1);
            return Some(Piece::EscapedBackslash);
        }
        if let Some(escape) = Escape::at_start(rest) {
            points.nth(escape.len() - 1);
            return Some(Piece::Escape(escape));
        }
        points.next().map(Piece::Character)
    })
}

fn is_hidden(point: u32) -> bool {
    match point {
        0x09 | 0x0A => false,
        0..0x20 | 0x7F..=0x9F | 0x2028 | 0x2029 | 0xFEFF | 0xFFFE | 0xFFFF => true,
        _ => SURROGATES.contains(&point),
    }
}

impl Placeholders {
    /// The text with placeholders for what libyaml would misread. A text that uses both private-use planes and needs one
    /// is refused.
    pub fn hide(&mut self, text: &JsStr) -> Result<String, Refused> {
        let marked = text.strip_prefix(BYTE_ORDER_MARK);
        let hidden = self.hide_in(marked.unwrap_or(text))?;
        Ok(if marked.is_some() { [BYTE_ORDER_MARK, &hidden].concat() } else { hidden })
    }

    fn hide_in(&mut self, text: &JsStr) -> Result<String, Refused> {
        let needs_placeholder = |piece| match piece {
            Piece::EscapedBackslash => false,
            Piece::Escape(_) => true,
            Piece::Character(point) => is_hidden(point),
        };
        if !pieces(text).any(needs_placeholder) {
            // A text without a lone surrogate is UTF-8.
            return Ok(text.well_formed().into_owned());
        }
        let plane = unused_plane(text).ok_or(Refused)?;
        self.plane = Some(plane);
        let mut hidden = String::with_capacity(text.byte_len() + 8);
        for piece in pieces(text) {
            match piece {
                Piece::EscapedBackslash => hidden.push_str(r"\\"),
                Piece::Escape(escape) => {
                    let (place, _) = self.escapes.insert_full(escape);
                    hidden.push_str(&long_escape(plane, place));
                }
                Piece::Character(point) => {
                    let point = if is_hidden(point) { plane + point } else { point };
                    hidden.extend(char::from_u32(point));
                }
            }
        }
        Ok(hidden)
    }

    /// Gives each anchor and alias whose name libyaml does not take a name it takes. libyaml takes ASCII letters, digits,
    /// `_` and `-`; here a name is any text without white space and flow indicators.
    pub fn rename_anchors(&mut self, text: &str) -> String {
        let mut prefix = "m1l0anchor".to_owned();
        while text.contains(&prefix) {
            prefix.push('x');
        }
        self.name_prefix = prefix;
        let mut renamed = String::with_capacity(text.len());
        let mut before = '\n';
        let mut rest = text;
        while let Some(character) = rest.chars().next() {
            rest = &rest[character.len_utf8()..];
            renamed.push(character);
            if matches!(character, '&' | '*') && matches!(before, ' ' | '\t' | '\n' | '[' | '{' | ',') {
                let end = rest.find([' ', '\t', '\n', ',', '[', ']', '{', '}']).unwrap_or(rest.len());
                let name = &rest[..end];
                if !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
                    let (place, _) = self.names.insert_full(name.to_owned());
                    renamed.push_str(&self.placeholder_name(place));
                    rest = &rest[end..];
                    before = 'z';
                    continue;
                }
            }
            before = character;
        }
        renamed
    }

    /// The names given to anchors.
    pub fn names(&self) -> impl Iterator<Item = String> {
        (0..self.names.len()).map(|place| self.placeholder_name(place))
    }

    fn placeholder_name(&self, place: usize) -> String {
        format!("{}{place}z", self.name_prefix)
    }

    /// What a text of the document stands for: each placeholder becomes what it hides (an escape its meaning where the
    /// scalar read the escape, and its own text where it did not), and two surrogates that became adjacent the pair they
    /// form.
    pub fn reveal(&self, text: &str) -> JsString {
        let text = self.with_names(text);
        let Some(plane) = self.plane else { return text.into() };
        let text = self.with_escapes(&text, plane);
        let mut units = Vec::with_capacity(text.len());
        for character in text.chars() {
            match self.hidden_unit(u32::from(character), plane) {
                Some(unit) => units.push(unit),
                None => units.extend_from_slice(character.encode_utf16(&mut [0; 2])),
            }
        }
        from_utf16(&units)
    }

    /// The code unit a character stands for when it is a placeholder.
    fn hidden_unit(&self, character: u32, plane: u32) -> Option<u16> {
        let offset = u16::try_from(character.checked_sub(plane)?).ok()?;
        if is_hidden(u32::from(offset)) {
            return Some(offset);
        }
        let place = u32::from(offset).checked_sub(ESCAPES)?;
        self.escapes.get_index(place as usize)?.unit()
    }

    /// The text with the names of anchors as they were written, wherever they stand in it.
    fn with_names<'t>(&self, text: &'t str) -> Cow<'t, str> {
        if self.names.is_empty() {
            return text.into();
        }
        // No text holds the prefix but in the names given.
        let mut parts = text.split(&self.name_prefix);
        let mut revealed = parts.next().unwrap_or_default().to_owned();
        for part in parts {
            let (place, rest) = part.split_once('z').unwrap_or_default();
            let name = place.parse().ok().and_then(|place| self.names.get_index(place));
            revealed.extend([name.map_or("", String::as_str), rest]);
        }
        revealed.into()
    }

    /// The text with the escapes that a scalar did not read as they were written.
    fn with_escapes<'t>(&self, text: &'t str, plane: u32) -> Cow<'t, str> {
        if self.escapes.is_empty() || !text.contains(r"\U") {
            return text.into();
        }
        let mut revealed = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find(r"\U") {
            let (before, from) = rest.split_at(at);
            revealed.push_str(before);
            let escape = from.get(2..10).and_then(|digits| {
                let place = u32::from_str_radix(digits, 16).ok()?.checked_sub(plane + ESCAPES)? as usize;
                from.starts_with(&long_escape(plane, place)).then(|| self.escapes.get_index(place))?
            });
            let (text, length) = escape.map_or((r"\U".to_owned(), 2), |escape| (escape.text(), 10));
            revealed.push_str(&text);
            rest = &from[length..];
        }
        revealed.push_str(rest);
        revealed.into()
    }
}

/// The escape that stands for the escape at that place, in a scalar that reads escapes the character that does.
fn long_escape(plane: u32, place: usize) -> String {
    format!(r"\U{:08X}", plane + ESCAPES + place as u32)
}

/// The private-use plane the text holds no character of, and no escape of what may be a placeholder.
fn unused_plane(text: &JsStr) -> Option<u32> {
    let escaped = |escape: &[u8]| {
        let digits = std::str::from_utf8(escape.strip_prefix(br"\U")?).ok()?;
        u32::from_str_radix(digits, 16).ok()
    };
    let escaped: Vec<u32> = text.as_bytes().windows(r"\U".len() + 8).filter_map(escaped).collect();
    let is_used = |plane: u32| {
        let may_be_placeholder = |point: &u32| {
            let offset = point & 0xFFFF;
            point - offset == plane && (is_hidden(offset) || (ESCAPES..*SURROGATES.start()).contains(&offset))
        };
        text.code_points().any(|point| point & !0xFFFF == plane) || escaped.iter().any(may_be_placeholder)
    };
    PLANES.into_iter().find(|plane| !is_used(*plane))
}
