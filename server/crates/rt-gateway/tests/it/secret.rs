//! The model secret of a development assembly.

use domain::{Code, code_of};
use rt_gateway::{model_secret_file_loader, parse_model_secret};

#[test]
fn reads_the_key_of_a_secret_for_the_configured_model_only() {
    let parsed = |secret: &str| parse_model_secret(secret, "fixture-model").map_err(|error| code_of(&error));
    assert_eq!(parsed(r#"{"apiKey":"test-key","model":"fixture-model"}"#).as_deref(), Ok("test-key"));
    assert_eq!(
        parsed("{\"model\":\"fixture-model\",\"apiKey\":\"\\ufeff test-key\\n\"}").as_deref(),
        Ok("test-key")
    );
    let long = format!(r#"{{"apiKey":"{}","model":"fixture-model"}}"#, "k".repeat(64 * 1024));
    for secret in [
        "",
        "{}",
        "null",
        "test-key",
        r#"["test-key","fixture-model"]"#,
        r#"{"apiKey":"","model":"fixture-model"}"#,
        r#"{"apiKey":" ","model":"fixture-model"}"#,
        r#"{"apiKey":"test key","model":"fixture-model"}"#,
        r#"{"apiKey":1,"model":"fixture-model"}"#,
        r#"{"apiKey":"test-key"}"#,
        r#"{"apiKey":"test-key","model":"other-model"}"#,
        r#"{"apiKey":"test-key","model":"fixture-model","endpoint":"https://attacker.example/"}"#,
        &long,
    ] {
        assert_eq!(parsed(secret), Err(Code::NotReady), "{secret:.80}");
    }
    let blank = parse_model_secret(r#"{"apiKey":"test-key","model":" "}"#, " ");
    assert_eq!(code_of(&blank.unwrap_err()), Code::NotReady);
}

#[test]
fn a_loader_reads_the_secret_file_every_time() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("model-secret.json");
    let load = model_secret_file_loader(&path, "fixture-model");
    let loaded = || load().map_err(|error| code_of(&error));
    assert_eq!(loaded(), Err(Code::NotReady));
    std::fs::write(&path, r#"{"apiKey":"","model":"fixture-model"}"#).unwrap();
    assert_eq!(loaded(), Err(Code::NotReady));
    std::fs::write(&path, r#"{"apiKey":"configured-test-key","model":"fixture-model"}"#).unwrap();
    assert_eq!(loaded().as_deref(), Ok("configured-test-key"));
}
