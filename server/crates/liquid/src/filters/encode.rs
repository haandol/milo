//! The filters that write a text in another form.

use std::sync::LazyLock;

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use jsjson::{JsStr, JsString, decode_utf8};
use regex::Regex;
use sha2::{Digest, Sha256};

use super::{Outcome, argument, claimed_text};
use crate::evaluate::Context;
use crate::value::{RenderError, Value, is_inherited};
use crate::{json, units};

/// `encodeURIComponent`, which fails at a lone surrogate, and then these replacements. The escapes are claimed too: they
/// may be nine times as long as the text.
fn encoded(context: &Context<'_>, value: &Value, then: &[(&str, &str)]) -> Outcome {
    let text = js::try_encode_uri_component(&claimed_text(context, value)?).map_err(|_| RenderError)?;
    context.limits.claim(text.len())?;
    Ok(units::replace_each(JsStr::new(&text), then).into())
}

pub fn url_encode(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    encoded(context, &value, &[("%20", "+")])
}

pub fn cgi_escape(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    encoded(context, &value, &[("%20", "+"), ("!", "%21"), ("'", "%27"), ("(", "%28"), (")", "%29"), ("*", "%2A")])
}

/// Escapes what no address may hold, leaving the characters that part one.
pub fn uri_escape(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let parting = [
        ("%3B", ";"),
        ("%2C", ","),
        ("%2F", "/"),
        ("%3F", "?"),
        ("%3A", ":"),
        ("%40", "@"),
        ("%26", "&"),
        ("%3D", "="),
        ("%2B", "+"),
        ("%24", "$"),
        ("%23", "#"),
        ("%5B", "["),
        ("%5D", "]"),
    ];
    encoded(context, &value, &parting)
}

/// `decodeURIComponent` of the text with a space for each `+`. A malformed escape fails.
pub fn url_decode(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = units::replace_each(&claimed_text(context, &value)?, &[("+", " ")]);
    let mut out = JsString::new();
    let mut rest: &JsStr = &text;
    while let Some(start) = rest.find("%") {
        out.push_str(rest.slice_bytes(0, start));
        let escapes = &rest.as_bytes()[start..];
        let escaped = escapes.chunks(3).map_while(escaped_byte).collect::<Vec<u8>>();
        out.push_str(str::from_utf8(&escaped).ok().filter(|text| !text.is_empty()).ok_or(RenderError)?);
        rest = rest.slice_bytes(start + 3 * escaped.len(), rest.byte_len());
    }
    out.push_str(rest);
    Ok(out.into())
}

/// The byte that `%` and two hexadecimal digits state.
fn escaped_byte(escape: &[u8]) -> Option<u8> {
    let &[b'%', high, low] = escape else { return None };
    let digit = |digit: u8| char::from(digit).to_digit(16).and_then(|digit| u8::try_from(digit).ok());
    Some(digit(high)? << 4 | digit(low)?)
}

/// The text with a hyphen for each run of characters its mode does not keep, in lowercase unless the second argument
/// says to keep the case. An unknown mode keeps every character.
pub fn slugify(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    static DEFAULT: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"[^\p{M}\p{L}\p{Nd}]+"));
    static PRETTY: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"[^\p{M}\p{L}\p{Nd}._~!$&'()+,;=@]+"));
    static ASCII: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern("[^a-zA-Z0-9]+"));

    let text = units::joined(&claimed_text(context, &value)?);
    let hyphenated = |dropped: &Regex| JsString::from(dropped.replace_all(&text.well_formed(), "-"));
    let mode = argument(arguments, 0);
    let name = mode.defined().map_or_else(|| "default".into(), |mode| JsString::clone(&mode.to_text()));
    let slug = match name.to_str() {
        Some("raw") => Some(units::replace_spaces(&text, "-")),
        Some("latin") if mode.is_text("latin") => {
            let plain = units::replace_each(&text, &LATIN);
            Some(DEFAULT.replace_all(&plain.well_formed(), "-").into())
        }
        Some("default" | "latin") => Some(hyphenated(&DEFAULT)),
        Some("pretty") => Some(hyphenated(&PRETTY)),
        Some("ascii") => Some(hyphenated(&ASCII)),
        // The engine finds a member of every object where its patterns stand, and searches for that one's text.
        Some(inherited) if is_inherited(&name) => {
            let source = match inherited {
                "constructor" => "function Object() { [native code] }".to_owned(),
                "__proto__" => "[object Object]".to_owned(),
                _ => format!("function {inherited}() {{ [native code] }}"),
            };
            Some(units::replace_one(&text, JsStr::new(&source), JsStr::new("-"), units::find))
        }
        _ => None,
    };
    let slug = match &slug {
        Some(slug) => {
            let slug = slug.strip_prefix("-").unwrap_or(slug);
            slug.strip_suffix("-").unwrap_or(slug)
        }
        None => &text,
    };
    let keeps_case = argument(arguments, 1).is_truthy();
    Ok(if keeps_case { slug.to_owned() } else { units::lower(slug) }.into())
}

/// Latin letters with their accents, and what the mode `latin` writes for them.
const LATIN: [(&str, &str); 36] = [
    ("à", "a"),
    ("á", "a"),
    ("â", "a"),
    ("ã", "a"),
    ("ä", "a"),
    ("å", "a"),
    ("æ", "ae"),
    ("ç", "c"),
    ("è", "e"),
    ("é", "e"),
    ("ê", "e"),
    ("ë", "e"),
    ("ì", "i"),
    ("í", "i"),
    ("î", "i"),
    ("ï", "i"),
    ("ð", "d"),
    ("ñ", "n"),
    ("ò", "o"),
    ("ó", "o"),
    ("ô", "o"),
    ("õ", "o"),
    ("ö", "o"),
    ("ø", "o"),
    ("ù", "u"),
    ("ú", "u"),
    ("û", "u"),
    ("ü", "u"),
    ("ý", "y"),
    ("ÿ", "y"),
    ("ß", "ss"),
    ("œ", "oe"),
    ("þ", "th"),
    ("ẞ", "SS"),
    ("Œ", "OE"),
    ("Þ", "TH"),
];

pub fn base64_encode(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    Ok(BASE64_STANDARD.encode(text.well_formed().as_bytes()).into())
}

/// `atob`, which fails at anything that is no base64, and the text of the bytes.
pub fn base64_decode(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    let mut digits: Vec<u8> = text.as_bytes().to_vec();
    digits.retain(|byte| !byte.is_ascii_whitespace());
    if digits.len() % 4 == 0 {
        for _ in 0..2 {
            digits.pop_if(|digit| *digit == b'=');
        }
    }
    let valid = |digit: &u8| digit.is_ascii_alphanumeric() || matches!(digit, b'+' | b'/');
    if digits.len() % 4 == 1 || !digits.iter().all(valid) {
        return Err(RenderError);
    }
    Ok(JsString::from(decode_utf8(&js::decode_base64(&digits))).into())
}

pub fn sha256(context: &mut Context<'_>, value: Value, _: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    Ok(format!("{:x}", Sha256::digest(text.well_formed().as_bytes())).into())
}

/// The HMAC-SHA-256 (RFC 2104) of the text under the argument's.
pub fn hmac_sha256(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let text = claimed_text(context, &value)?;
    let key = claimed_text(context, argument(arguments, 0))?;
    let key = key.well_formed();
    let mut block = [0u8; 64];
    match block.get_mut(..key.len()) {
        Some(start) => start.copy_from_slice(key.as_bytes()),
        None => block[..32].copy_from_slice(&Sha256::digest(key.as_bytes())),
    }
    let inner =
        Sha256::new().chain_update(block.map(|byte| byte ^ 0x36)).chain_update(text.well_formed().as_bytes());
    let outer = Sha256::new().chain_update(block.map(|byte| byte ^ 0x5c)).chain_update(inner.finalize());
    Ok(format!("{:x}", outer.finalize()).into())
}

/// `JSON.stringify` with the indentation of the argument.
pub fn to_json(context: &mut Context<'_>, value: Value, arguments: &[Value]) -> Outcome {
    let gap = json::gap(argument(arguments, 0));
    json::claim(context.limits, &value, &gap, 0)?;
    let text = json::stringify(&value, &gap);
    Ok(text.map_or(Value::Undefined, Value::from))
}
