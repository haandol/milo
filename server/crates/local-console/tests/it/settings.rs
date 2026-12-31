use local_console::parse;

fn with_api(api: &str) -> Vec<String> {
    ["serve", "--web", "/web", "--api", api].map(str::to_owned).to_vec()
}

#[test]
fn the_console_listens_on_loopback_and_asks_the_api_there_unless_told_otherwise() {
    let settings = parse(&["serve", "--web", "/web"]).unwrap();
    assert_eq!((settings.listen.as_str(), settings.api.as_str()), ("127.0.0.1:4311", "127.0.0.1:4310"));

    let settings = parse(&["serve", "-listen=0.0.0.0:80", "--web=/web", "-api", "http://localhost:1/"]).unwrap();
    assert_eq!((settings.listen.as_str(), settings.api.as_str()), ("0.0.0.0:80", "localhost:1"));
    assert_eq!(settings.web.to_str(), Some("/web"));
}

#[test]
fn the_api_is_taken_only_on_loopback_and_by_a_plain_http_origin() {
    for api in ["http://127.0.0.1:4310", "http://localhost:4310/", "http://[::1]:4310", "http://127.0.0.2:4310"] {
        assert!(parse(&with_api(api)).is_ok(), "{api}");
    }
    for api in [
        "http://api:4310",
        "http://10.0.0.5:4310",
        "http://0.0.0.0:4310",
        "http://[::]:4310",
        "http://localhost.example:4310",
        "http://127.0.0.1.example:4310",
        "https://127.0.0.1:4310",
        "http://user:pass@127.0.0.1:4310",
        "http://127.0.0.1:4310@api:80",
        "http://127.0.0.1:4310/api",
        "http://127.0.0.1:4310?x=1",
        "http://127.0.0.1:4310#x",
        "127.0.0.1:4310",
        "",
    ] {
        assert!(parse(&with_api(api)).is_err(), "{api}");
    }
}

#[test]
fn arguments_that_are_not_those_of_the_usage_are_refused() {
    for arguments in [
        &[][..],
        &["probe"],
        &["serve"],
        &["serve", "--web"],
        &["serve", "--web", ""],
        &["serve", "--web", "/web", "extra"],
        &["serve", "--web", "/web", "--port", "1"],
        &["serve", "--web", "/web", "--listen", "4311"],
        &["serve", "--web", "/web", "--listen", ":4311"],
        &["serve", "--web", "/web", "--listen", "127.0.0.1"],
    ] {
        assert!(parse(arguments).is_err(), "{arguments:?}");
    }
}
