use std::sync::Arc;

use base::Result;
use ctx::Ctx;
use domain::Code;
use jsjson::{Raw, Value, obj};
use platform::{ensure_no_project_secret, redact_prose};
use store::Redactor;

use crate::support::{Memory, cases, code, recorded};

fn store_of(secrets: impl IntoIterator<Item = String>) -> Arc<Memory> {
    Arc::new(Memory { redactor: Redactor::of(secrets), ..Memory::default() })
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|text| text.as_js().unwrap().lossy().into_owned()).collect()
}

#[tokio::test]
async fn a_persons_text_is_checked_and_redacted_as_recorded() {
    let recording = recorded("typescript-platform.json");
    let store = store_of(texts(recording.member("secrets")));
    let prose = texts(recording.member("prose"));
    let prose: Vec<&str> = prose.iter().map(String::as_str).collect();
    let ctx = Ctx::background();
    for case in cases(&recording, "person") {
        let value = case.member("value");
        let described = value.to_json();

        let checked = ensure_no_project_secret(&ctx, &*store, "p-1", value).await;
        let expected = case.text("assert");
        assert_eq!(code(&checked).map_or("ok", Code::as_str), expected, "{described}");

        let redacted = redact_prose(&ctx, &*store, "p-1", value.clone(), &prose).await;
        let expected = case.object("redacted").unwrap();
        match expected.string("error") {
            Some(refused) => assert_eq!(code(&redacted), Code::parse(&refused.lossy()), "{described}"),
            None => assert_eq!(redacted.unwrap().to_json(), expected.text("json"), "{described}"),
        }
    }
}

#[tokio::test]
async fn a_secret_is_refused_wherever_redaction_would_change_the_meaning() {
    let store = store_of(["sk-live-123".to_owned()]);
    let ctx = Ctx::background();
    let redacted = async |value: Value| redact_prose(&ctx, &*store, "p-1", value, &["body"]).await;

    let sent = obj! { "body" => "one sk-live-123", "tags" => vec!["t"], "revision" => 1 };
    assert_eq!(
        redacted(sent.into()).await.unwrap().to_json(),
        r#"{"body":"one [redacted]","tags":["t"],"revision":1}"#
    );
    for refused in [
        Value::from(vec!["sk-live-123"]),
        obj! { "id" => "sk-live-123" }.into(),
        obj! { "sk-live-123" => 1 }.into(),
        // The members of a prose member are not prose themselves.
        obj! { "body" => obj! { "path" => "sk-live-123" } }.into(),
    ] {
        assert_eq!(code(&redacted(refused.clone()).await), Some(Code::InvalidInput), "{}", refused.to_json());
        let checked = ensure_no_project_secret(&ctx, &*store, "p-1", &refused).await;
        assert_eq!(code(&checked), Some(Code::InvalidInput), "{}", refused.to_json());
    }
}

/// Raw JSON is checked as what it says, and is refused when it cannot be read.
#[tokio::test]
async fn raw_json_does_not_hide_a_secret() {
    let store = store_of(["sk-live-123".to_owned()]);
    let ctx = Ctx::background();
    let raw = |text: &str| Value::from(obj! { "body" => Value::Raw(Raw::from(text.to_owned())) });
    for (text, stored) in [
        (r#""sk-l\u0069ve-123""#, Some(r#"{"body":"[redacted]"}"#)),
        (r#""plain""#, Some(r#"{"body":"plain"}"#)),
        ("{", None),
    ] {
        let redacted: Result<Value> = redact_prose(&ctx, &*store, "p-1", raw(text), &["body"]).await;
        assert_eq!(redacted.ok().map(|value| value.to_json()).as_deref(), stored, "{text}");
        let is_clean = ensure_no_project_secret(&ctx, &*store, "p-1", &raw(text)).await.is_ok();
        assert_eq!(is_clean, text == r#""plain""#, "{text}");
    }
}

#[tokio::test]
async fn a_failed_read_of_the_secrets_fails_the_check() {
    let store = Memory::default();
    store.fail_with(Code::ProviderUnavailable);
    let ctx = Ctx::background();
    let checked = ensure_no_project_secret(&ctx, &store, "p-1", &"text".into()).await;
    assert_eq!(code(&checked), Some(Code::ProviderUnavailable));
    let redacted = redact_prose(&ctx, &store, "p-1", "text".into(), &[]).await;
    assert_eq!(code(&redacted), Some(Code::ProviderUnavailable));
}
