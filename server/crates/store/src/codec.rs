//! Sealing of credentials, keyed digests, and the redaction of sensitive values.

use std::fmt;
use std::sync::{Mutex, PoisonError};

use base::Result;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use domain::{Code, ensure};
use indexmap::{IndexMap, IndexSet};
use js::{decode_base64, encode_uri_component};
use jsjson::JsStr;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, Tag, UnboundKey};
use ring::hmac;
use serde::{Deserialize, Serialize};

use crate::body::{self, Members};

/// The shortest value, in UTF-16 code units, that is redacted.
const MINIMUM_SENSITIVE: usize = 8;

/// A provider credential the store keeps sealed.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Credential {
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// A browser login's nonce. An event connection sealed before Milo stopped receiving webhooks may still carry
    /// its webhook secret here, which is read without error, kept redacted and used for nothing else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_secret: Option<String>,
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credential { … }")
    }
}

/// Seals credentials bound to their project and record, and knows the values to redact.
pub struct Codec {
    seal: LessSafeKey,
    digest: hmac::Key,
    /// The sensitive values of the process, in the order they were registered.
    registered: Mutex<IndexSet<String>>,
}

impl Codec {
    /// A codec with the installation's data key: 32 bytes as hex, and not ready with any other.
    pub fn new(key: &str) -> Result<Codec> {
        let bytes = leading_hex(key);
        ensure(bytes.len() == 32, Code::NotReady)?;
        let codec = Codec {
            seal: LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| Code::NotReady)?),
            digest: hmac::Key::new(hmac::HMAC_SHA256, &bytes),
            registered: Mutex::default(),
        };
        codec.register(key);
        Ok(codec)
    }

    /// Adds a value every redaction replaces, when it is long enough.
    pub fn register(&self, value: &str) {
        if is_sensitive(value) {
            let mut registered = self.registered.lock().unwrap_or_else(PoisonError::into_inner);
            if !registered.contains(value) {
                registered.insert(value.to_owned());
            }
        }
    }

    /// The credential's JSON under AES-256-GCM with the project and record as additional data, written as
    /// base64(iv).base64(tag).base64(ciphertext).
    pub fn seal(&self, project: &str, id: &str, credential: &Credential) -> Result<String> {
        let mut data = jsjson::encode(credential)?.into_bytes();
        let mut iv = [0; NONCE_LEN];
        getrandom::fill(&mut iv)?;
        let nonce = Nonce::assume_unique_for_key(iv);
        let sealed = self.seal.seal_in_place_separate_tag(nonce, bound_to(project, id), &mut data);
        let tag = sealed.map_err(|_| Code::InternalError)?;
        Ok(format!("{}.{}.{}", STANDARD.encode(iv), STANDARD.encode(tag), STANDARD.encode(data)))
    }

    /// The credential of a sealed text; not ready when it is unreadable or another project's or record's.
    pub fn open(&self, project: &str, id: &str, sealed: &str) -> Result<Credential> {
        self.opened(project, id, sealed).ok_or_else(|| Code::NotReady.error())
    }

    fn opened(&self, project: &str, id: &str, sealed: &str) -> Option<Credential> {
        let mut parts = sealed.split('.').map(decode_base64);
        let (iv, tag, mut data) = (parts.next()?, parts.next()?, parts.next()?);
        let nonce = Nonce::try_assume_unique_for_key(&iv).ok()?;
        let tag = Tag::try_from(&*tag).ok()?;
        let plain = self.seal.open_in_place_separate_tag(nonce, bound_to(project, id), tag, &mut data, 0..).ok()?;
        jsjson::decode(plain).ok()
    }

    /// A keyed digest of the value, kept apart for each purpose.
    pub fn fingerprint(&self, purpose: &str, value: &str) -> String {
        hex::encode(hmac::sign(&self.digest, format!("milo:{purpose}\0{value}").as_bytes()))
    }

    /// Redacts the registered values and then, for each credential, its token, its webhook secret and the texts of
    /// a token that is a JSON object.
    pub fn redactor(&self, credentials: &[Credential]) -> Redactor {
        let mut values = self.registered.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for credential in credentials {
            let texts =
                if credential.token.starts_with('{') { object_texts(&credential.token) } else { Vec::new() };
            let secrets = [Some(credential.token.clone()), credential.webhook_secret.clone()].into_iter().flatten();
            values.extend(secrets.chain(texts).filter(|value| is_sensitive(value)));
        }
        Redactor::of(values)
    }
}

/// Replaces sensitive values in texts of one project. It holds what was known when it was made and is not kept
/// across requests.
#[derive(Clone)]
pub struct Redactor {
    /// Each value, and after it the value as `encodeURIComponent` writes it.
    forms: Vec<String>,
}

impl Redactor {
    /// Replaces exactly these values, whatever their length. Code outside the store gets a redactor of one of its
    /// projects; this is for a test's stand-in of the store.
    #[doc(hidden)]
    pub fn of(values: impl IntoIterator<Item = String>) -> Redactor {
        let forms = values.into_iter().flat_map(|value| {
            let encoded = encode_uri_component(&value);
            [value, encoded]
        });
        Redactor { forms: forms.collect() }
    }

    /// The text with every sensitive value as `[redacted]`. The values are replaced one after the other: one that is
    /// part of a later one leaves the rest of it.
    pub fn redact(&self, text: &str) -> String {
        self.forms.iter().fold(text.to_owned(), |text, form| {
            if text.contains(form.as_str()) { text.replace(form.as_str(), "[redacted]") } else { text }
        })
    }
}

impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Redactor { … }")
    }
}

fn is_sensitive(value: &str) -> bool {
    JsStr::new(value).length() >= MINIMUM_SENSITIVE
}

fn bound_to(project: &str, id: &str) -> Aad<String> {
    Aad::from(format!("{project}:{id}"))
}

/// The bytes of the leading pairs of hex digits, as Node's `Buffer.from(value, 'hex')` reads them.
fn leading_hex(value: &str) -> Vec<u8> {
    let digit = |byte: u8| char::from(byte).to_digit(16);
    let (pairs, _) = value.as_bytes().as_chunks();
    pairs.iter().map_while(|[high, low]| Some((digit(*high)? << 4 | digit(*low)?) as u8)).collect()
}

/// The string values of a JSON object as `Object.values` lists them: the keys that are array indices first, in
/// ascending order, then the others in the order they first appear, each with its last value.
fn object_texts(object: &str) -> Vec<String> {
    let Some(members) = Members::of(object.as_bytes()) else { return Vec::new() };
    let mut last: IndexMap<&str, &[u8]> = IndexMap::new();
    for (key, value) in members.iter() {
        last.insert(key, value);
    }
    let (mut indexed, named): (Vec<_>, Vec<_>) = last.into_iter().partition(|(key, _)| array_index(key).is_some());
    indexed.sort_by_key(|(key, _)| array_index(key));
    let values = indexed.into_iter().chain(named).map(|(_, value)| value);
    values.filter(|value| body::is_string(value)).map(body::string).collect()
}

/// The key as an array index: a canonical integer below 2^32-1.
fn array_index(key: &str) -> Option<u32> {
    let index = key.parse::<u32>().ok().filter(|index| *index != u32::MAX)?;
    (index.to_string() == key).then_some(index)
}
