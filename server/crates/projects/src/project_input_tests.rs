use cstore::DevelopmentCheck;
use domain::{Code, code_of};
use jsjson::{Object, Value, obj, parse};
use loop_records::check_object;

use crate::project_input::{ProjectInput, url_origin};

fn github_input() -> Object {
    obj! {
        "name" => "orders",
        "provider" => "github",
        "origin" => "https://api.github.com",
        "repository" => "team/orders",
        "branch" => "main",
        "token" => "fixture-source-secret",
        "requiredCi" => Value::Array(Vec::new()),
        "checks" => Value::Array(Vec::new()),
    }
}

/// The registered checks the text holds, or the code they are refused with.
fn checks(text: &str) -> Result<Vec<DevelopmentCheck>, Code> {
    let input = github_input().with("checks", parse(text).unwrap());
    ProjectInput::read(&input.into()).map(|input| input.checks).map_err(|error| code_of(&error))
}

fn stored(checks: &[DevelopmentCheck]) -> String {
    checks.iter().map(check_object).collect::<Value>().to_json()
}

#[test]
fn a_check_may_declare_a_time_limit_within_its_bounds() {
    for limit in ["1000", "3600000"] {
        let text = format!(r#"[{{"name":"unit","command":["npm","test"],"kind":"test","timeoutMs":{limit}}}]"#);
        assert_eq!(stored(&checks(&text).unwrap()), text);
    }
    for limit in ["999", "3600001", "1500.5", r#""5000""#, "null"] {
        let text = format!(r#"[{{"name":"unit","command":["npm","test"],"timeoutMs":{limit}}}]"#);
        assert_eq!(checks(&text), Err(Code::InvalidInput), "{limit}");
    }
}

#[test]
fn a_check_may_declare_a_known_kind() {
    let text = r#"[{"name":"unit","command":["npm","test"],"kind":"test"},{"name":"other","command":["x"]}]"#;
    assert_eq!(stored(&checks(text).unwrap()), text);
    for kind in [r#""unit""#, "3", "null"] {
        let text = format!(r#"[{{"name":"unit","command":["npm","test"],"kind":{kind}}}]"#);
        assert_eq!(checks(&text), Err(Code::InvalidInput), "{kind}");
    }
}

/// The origin the installation's list is compared with has one form, whatever the URL that names it.
#[test]
fn an_origin_is_the_scheme_host_and_uncommon_port_of_a_url() {
    for (text, origin) in [
        ("https://api.github.com", Some("https://api.github.com")),
        ("HTTPS://API.GitHub.com:443/repos?x=1#y", Some("https://api.github.com")),
        ("https://user:secret@api.github.com/", Some("https://api.github.com")),
        ("https://api.github.com@other.example.test/", Some("https://other.example.test")),
        ("http://localhost:8080/", Some("http://localhost:8080")),
        ("http://localhost:80", Some("http://localhost")),
        ("https://localhost:80", Some("https://localhost:80")),
        ("https://[::1]/", Some("https://[::1]")),
        ("https://[2001:DB8::1]:8443/repos", Some("https://[2001:db8::1]:8443")),
        ("https://[::1]:443", Some("https://[::1]")),
        ("file:///etc/passwd", Some("null")),
        ("api.github.com", None),
        ("//api.github.com", None),
        ("mailto:someone@example.test", None),
        ("https:///repos", None),
        ("https://api.github.com:port", None),
        ("", None),
    ] {
        assert_eq!(url_origin(text).as_deref(), origin, "{text}");
    }
}
