//! The headers of an HTTP/1 message.

use std::collections::BTreeMap;

use bytes::Bytes;

#[cfg(test)]
#[path = "headers_tests.rs"]
mod tests;

/// The headers of a message by their names, which are kept as `Content-Type` is written, with the values of each in
/// their order.
#[derive(Clone, Default)]
pub(crate) struct Headers(BTreeMap<String, Vec<Vec<u8>>>);

impl Headers {
    /// Reads the lines of a header block. A line that starts with a blank continues the one before. A field with a space
    /// in its name is not taken over.
    pub fn parse(lines: &[Bytes]) -> Option<Headers> {
        let mut fields: Vec<(&[u8], Vec<u8>)> = Vec::new();
        for line in lines {
            if line.first().is_some_and(|byte| is_blank(*byte)) {
                let (_, value) = fields.last_mut()?;
                value.push(b' ');
                value.extend_from_slice(trimmed(line));
            } else {
                let mut parts = line.splitn(2, |byte| *byte == b':');
                let (name, value) = (parts.next()?, parts.next()?);
                fields.push((name, trimmed(value).to_vec()));
            }
        }
        let mut headers = Headers::default();
        for (name, value) in fields {
            let named = !name.is_empty() && name.iter().all(|byte| is_token(*byte) || *byte == b' ');
            if !named || value.iter().any(|byte| byte.is_ascii_control() && *byte != b'\t') {
                return None;
            }
            if !name.contains(&b' ') {
                headers.0.entry(canonical_name(name)).or_default().push(trimmed_start(&value).to_vec());
            }
        }
        headers.obey_pragma();
        Some(headers)
    }

    /// Caches must treat `Pragma: no-cache` like `Cache-Control: no-cache` (RFC 7234, 5.4).
    fn obey_pragma(&mut self) {
        if self.first("Pragma") == Some(b"no-cache") && self.all("Cache-Control").is_empty() {
            self.set("Cache-Control", "no-cache");
        }
    }

    /// The values of `name`.
    pub fn all(&self, name: &str) -> &[Vec<u8>] {
        self.0.get(name).map(Vec::as_slice).unwrap_or_default()
    }

    /// The first value of `name`; None when there is none or it is empty.
    pub fn first(&self, name: &str) -> Option<&[u8]> {
        self.all(name).first().map(Vec::as_slice).filter(|value| !value.is_empty())
    }

    /// The elements of the comma-separated lists `name` holds, in lower case.
    pub fn elements(&self, name: &str) -> impl Iterator<Item = String> {
        let lists = self.all(name).iter().map(|value| String::from_utf8_lossy(value).to_lowercase());
        lists.flat_map(|list| list.split(',').map(|element| element.trim().to_owned()).collect::<Vec<_>>())
    }

    /// Whether a list `name` holds names `element`, which is in lower case.
    pub fn lists(&self, name: &str, element: &str) -> bool {
        self.elements(name).any(|listed| listed == element)
    }

    pub fn set(&mut self, name: &str, value: impl Into<Vec<u8>>) {
        self.0.insert(name.to_owned(), vec![value.into()]);
    }

    /// The headers without those that describe one connection, those the `Connection` header lists, and those the proxy
    /// states itself.
    pub fn forwarded(&self) -> Headers {
        const DROPPED: [&str; 11] = [
            "Connection",
            "Content-Length",
            "Host",
            "Keep-Alive",
            "Proxy-Authenticate",
            "Proxy-Authorization",
            "Proxy-Connection",
            "Te",
            "Trailer",
            "Transfer-Encoding",
            "Upgrade",
        ];
        let listed: Vec<_> = self.elements("Connection").collect();
        let mut forwarded = self.clone();
        forwarded.0.retain(|name, _| !DROPPED.contains(&name.as_str()) && !listed.contains(&name.to_lowercase()));
        forwarded
    }

    /// Writes one line for each value.
    pub fn write(&self, text: &mut Vec<u8>) {
        for (name, values) in &self.0 {
            for value in values {
                text.extend_from_slice(name.as_bytes());
                text.extend_from_slice(b": ");
                text.extend_from_slice(trimmed(value));
                text.extend_from_slice(b"\r\n");
            }
        }
    }
}

fn canonical_name(name: &[u8]) -> String {
    let mut starts_word = true;
    let canonical = name.iter().map(|byte| {
        let byte = if starts_word { byte.to_ascii_uppercase() } else { byte.to_ascii_lowercase() };
        starts_word = byte == b'-';
        char::from(byte)
    });
    canonical.collect()
}

pub(crate) fn is_token(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn is_blank(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

pub(crate) fn trimmed(text: &[u8]) -> &[u8] {
    trimmed_end(trimmed_start(text))
}

fn trimmed_start(mut text: &[u8]) -> &[u8] {
    while let Some((_, rest)) = text.split_first().filter(|(first, _)| is_blank(**first)) {
        text = rest;
    }
    text
}

pub(crate) fn trimmed_end(mut text: &[u8]) -> &[u8] {
    while let Some((_, rest)) = text.split_last().filter(|(last, _)| is_blank(**last)) {
        text = rest;
    }
    text
}
