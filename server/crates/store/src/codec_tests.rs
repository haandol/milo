use base::Result;
use domain::{Code, Failure};
use js::decode_base64;
use serde::Deserialize;

use crate::Credential;
use crate::codec::Codec;

const KEY: &str = "1111111111111111111111111111111111111111111111111111111111111111";

/// What the recorded behaviour made of values under [`KEY`].
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Recorded {
    fingerprints: Vec<[String; 3]>,
    redaction_input: String,
    redaction_output: String,
    credentials: Vec<Credential>,
    sealed: Sealed,
    lenient_fingerprint: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sealed {
    project_id: String,
    id: String,
    credential: Credential,
    sealed: String,
}

fn recorded() -> Recorded {
    jsjson::decode(include_bytes!("../testdata/typescript-codec.json")).unwrap()
}

fn codec() -> Codec {
    Codec::new(KEY).unwrap()
}

#[track_caller]
fn assert_not_ready<T>(answer: Result<T>) {
    assert!(answer.is_err_and(|error| error.is(&Failure { code: Code::NotReady })));
}

#[test]
fn fingerprints_are_the_recorded_ones() {
    let recorded = recorded();
    for [purpose, value, expected] in &recorded.fingerprints {
        assert_eq!(codec().fingerprint(purpose, value), *expected, "{purpose} {value}");
    }
    // A key is read up to its first pair that is not hex, so the same 32 bytes are the same key.
    let lenient = Codec::new(&format!("{KEY}zz")).unwrap();
    assert_eq!(lenient.fingerprint("event", "delivery-1"), recorded.lenient_fingerprint);
}

#[test]
fn a_redaction_is_the_recorded_one() {
    let recorded = recorded();
    let codec = codec();
    for value in ["registered-sensitive", "short", "재료-비밀-값-여덟"] {
        codec.register(value);
    }
    assert_eq!(codec.redactor(&recorded.credentials).redact(&recorded.redaction_input), recorded.redaction_output);
}

#[test]
fn the_recorded_credential_opens_only_with_its_project_record_and_key() {
    let Sealed { project_id, id, credential, sealed } = recorded().sealed;
    assert!(codec().open(&project_id, &id, &sealed).unwrap() == credential);
    let other_key = Codec::new(&"22".repeat(32)).unwrap();
    for refused in [
        codec().open("another-project", &id, &sealed),
        codec().open(&project_id, "another-credential", &sealed),
        other_key.open(&project_id, &id, &sealed),
    ] {
        assert_not_ready(refused);
    }
}

#[test]
fn a_credential_is_sealed_as_an_iv_a_tag_and_a_ciphertext_of_its_own() {
    let codec = codec();
    let credential =
        Credential { token: "sealed-token".to_owned(), username: Some("user".to_owned()), ..Credential::default() };
    let sealed = codec.seal("project", "credential", &credential).unwrap();
    let parts: Vec<&str> = sealed.split('.').collect();
    let [iv, tag, ciphertext] = parts[..] else { panic!("{} parts", parts.len()) };
    assert_eq!((decode_base64(iv).len(), decode_base64(tag).len()), (12, 16));
    let plain = br#"{"token":"sealed-token","username":"user"}"#;
    assert_eq!(decode_base64(ciphertext).len(), plain.len());
    assert!(!sealed.contains("sealed-token"));
    assert!(codec.open("project", "credential", &sealed).unwrap() == credential);
    let again = codec.seal("project", "credential", &credential).unwrap();
    assert_ne!(again.split('.').next(), Some(iv), "two seals share an IV");
    let short_tag = format!("{iv}.AAAA.{ciphertext}");
    for broken in ["", "a.b", &format!("{iv}.{tag}"), &short_tag, &format!("AAAA.{tag}.{ciphertext}")] {
        let refused = codec.open("project", "credential", broken);
        assert_not_ready(refused);
    }
}

#[test]
fn a_key_of_other_than_thirty_two_bytes_is_not_ready() {
    for key in ["", "11", &"11".repeat(31), &"11".repeat(33), &"1g".repeat(32)] {
        assert_not_ready(Codec::new(key));
    }
}

#[test]
fn a_value_is_redacted_from_eight_utf16_units_also_as_a_url_carries_it() {
    let codec = codec();
    codec.register("seven77");
    codec.register("😀😀😀😀"); // Four characters of two units each.
    codec.register("a b/c?d&e=é");
    let redactor = codec.redactor(&[]);
    assert_eq!(redactor.redact("seven77 😀😀😀😀"), "seven77 [redacted]");
    assert_eq!(redactor.redact("?q=a%20b%2Fc%3Fd%26e%3D%C3%A9&x=1"), "?q=[redacted]&x=1");
    assert_eq!(redactor.redact(&format!("key {KEY}")), "key [redacted]", "the data key is not redacted");
}

#[test]
fn no_debug_text_shows_a_secret() {
    let credential = Credential {
        token: "secret-token".to_owned(),
        username: Some("user".to_owned()),
        webhook_secret: Some("secret-hook".to_owned()),
    };
    let redactor = codec().redactor(std::slice::from_ref(&credential));
    let shown = format!("{credential:?} {redactor:?}");
    assert!(!shown.contains("secret") && !shown.contains("1111"), "{shown}");
}
