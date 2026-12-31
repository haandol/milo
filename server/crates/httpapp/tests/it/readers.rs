//! The readers and writers of paths, queries, cookies and forms. The expected values were taken from the npm packages
//! `cookie` and `fast-querystring`, from a WHATWG URL parser and from `URLSearchParams`.

use ctx::Ctx;
use httpapp::{CookieOptions, Headers, Method, Request, SameSite, form_encode, request_target};
use jsjson::{arr, obj};

use crate::{answering, app_of, headers, request};

#[test]
fn a_cookie_is_the_first_value_of_its_name() {
    let cases: [(&str, &[(&str, Option<&str>)]); 6] = [
        ("a=1; b=2", &[("a", Some("1")), ("b", Some("2")), ("c", None)]),
        (" a = 1 ;b=%zz; a=3", &[("a", Some("1")), ("b", Some("%zz"))]),
        ("novalue; c=3", &[("c", Some("3")), ("novalue", None), ("", None)]),
        ("x", &[("x", None)]),
        ("=v; d=%E2%82%AC", &[("", Some("v")), ("d", Some("€"))]),
        (r#"e="q"; f=a=b"#, &[("e", Some(r#""q""#)), ("f", Some("a=b"))]),
    ];
    for (header, cookies) in cases {
        let request = Request::new(Method::GET, "/", headers([("cookie", header)]), "");
        for (name, value) in cookies {
            assert_eq!(request.cookie(name).as_deref(), *value, "{name:?} of {header:?}");
        }
    }
    assert_eq!(request(Method::GET, "/").cookie("a"), None);
}

#[test]
fn a_query_keeps_what_does_not_decode_and_every_value_of_a_repeated_name() {
    let cases = [
        ("a=1&a=2&b", obj! { "a" => arr!["1", "2"], "b" => "" }),
        ("c=%zz&d=a+b&e%20f=g", obj! { "c" => "%zz", "d" => "a b", "e f" => "g" }),
        ("=x&&h=1=2", obj! { "" => "x", "h" => "1=2" }),
        ("k=%E2%82%AC&k", obj! { "k" => arr!["€", ""] }),
        ("b=1&a=2&7=3", obj! { "7" => "3", "a" => "2", "b" => "1" }),
        ("", obj! {}),
    ];
    for (query, expected) in cases {
        assert_eq!(request(Method::GET, &format!("/x?{query}")).query_value(), expected, "{query:?}");
    }
}

#[test]
fn a_query_parameter_has_a_value_only_when_it_is_stated_once() {
    let request = request(Method::GET, "/x?a=1&b=2&b=3&c");
    assert_eq!(
        [request.query("a"), request.query("b"), request.query("c"), request.query("d")],
        [Some("1"), None, Some(""), None]
    );
}

#[test]
fn a_target_is_what_a_url_parser_makes_of_it() {
    let cases = [
        ("/a^b|c{d}e`f\"g<h>i j~k", "/a%5Eb|c%7Bd%7De%60f%22g%3Ch%3Ei%20j~k"),
        ("/api/./x/../session", "/api/session"),
        ("/api/%2e%2E/session", "/session"),
        ("/a\\b", "/a/b"),
        ("/\\evil/x", "/x"),
        ("/\\evil", "/"),
        ("//x/y", "//x/y"),
        ("/é/%zz", "/%C3%A9/%zz"),
        ("/a%2fb", "/a%2fb"),
        ("/a/.%2e/b", "/b"),
        ("/a/%2e/b", "/a/b"),
        ("/a\x7fb", "/a%7Fb"),
        ("/a/..", "/"),
        ("/a/.", "/a/"),
        ("/..", "/"),
        ("/q?x=1&y=<'>", "/q?x=1&y=%3C%27%3E"),
        ("/q?", "/q"),
    ];
    for (target, expected) in cases {
        assert_eq!(request_target(target), expected, "{target:?}");
    }
}

#[test]
fn a_form_is_encoded_as_url_search_params_encodes_it() {
    assert_eq!(form_encode([("a", "~*-._ !é%20"), ("b c", "")]), "a=%7E*-._+%21%C3%A9%2520&b+c=");
}

/// A route is matched against the path with its escapes decoded but the reserved ones and "%25"; a parameter is decoded
/// once more, so each escape is read once.
#[tokio::test]
async fn a_path_is_decoded_once() {
    let app = app_of(
        Method::GET,
        "/api/:name",
        answering(|request, _| Ok(obj! { "name" => request.param("name").unwrap_or_default() }.into())),
    );
    let cases = [
        ("/api/%73ession", "session"),
        ("/%61pi/%E2%82%AC", "€"),
        ("/api/a%2Fb%25c%41", "a/b%cA"),
        ("/api/%2525", "%25"),
        // What is no escape once the path was decoded is kept as written.
        ("/api/%25zz", "%zz"),
    ];
    for (path, name) in cases {
        let answer = app.serve(&Ctx::background(), request(Method::GET, path)).await;
        assert_eq!(answer.body, obj! { "name" => name }.to_json(), "{path}");
    }
    for path in ["/api/%zz", "/api/%E2%82", "/%ED%A0%80", "/%C0%80", "/%"] {
        let answer = app.serve(&Ctx::background(), request(Method::GET, path)).await;
        let expected = obj! {
            "error" => "Bad Request",
            "code" => "FST_ERR_BAD_URL",
            "message" => format!("'{path}' is not a valid url component"),
            "statusCode" => 400,
        };
        assert_eq!((answer.status, answer.body), (400, expected.to_json().into()), "{path}");
        assert_eq!(answer.headers.iter().map(|header| header.name).collect::<Vec<_>>(), ["content-type", "date"]);
    }
}

#[tokio::test]
async fn a_cookie_replaces_the_one_of_its_name_and_path_and_is_written_in_the_recorded_order() {
    let app = app_of(
        Method::GET,
        "/",
        answering(|_, response| {
            let lasting = CookieOptions {
                http_only: true,
                secure: true,
                max_age: Some(600),
                path: Some("/p"),
                ..CookieOptions::default()
            };
            response.set_cookie("a", "x y", lasting);
            response.set_cookie(
                "b",
                "1",
                CookieOptions { same_site: SameSite::Strict, ..CookieOptions::default() },
            );
            response.set_cookie("d", "ü;", lasting);
            response.set_cookie("a", "replaced", CookieOptions { path: Some("/p"), ..CookieOptions::default() });
            response.clear_cookie("c", CookieOptions::default());
            Ok(obj! {}.into())
        }),
    );
    let answer = app.serve(&Ctx::background(), request(Method::GET, "/")).await;
    assert_eq!(
        answer.cookies,
        [
            "a=replaced; Path=/p; SameSite=Lax",
            "b=1; SameSite=Strict",
            "d=%C3%BC%3B; Max-Age=600; Path=/p; HttpOnly; Secure; SameSite=Lax",
            "c=; Max-Age=0; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT; SameSite=Lax",
        ]
    );
}

#[tokio::test]
async fn only_a_body_of_json_or_plain_text_is_read() {
    let app = app_of(Method::POST, "/", answering(|request, _| Ok(request.json_body()?.into())));
    let cases = [
        ("application/json", 200),
        (" Application/JSON ; charset=utf-8", 200),
        ("text/plain", 200),
        ("application/json x", 400),
        ("application/x-www-form-urlencoded", 400),
        ("json", 400),
        ("", 400),
        ("undefined", 400),
    ];
    for (content_type, status) in cases {
        let request = Request::new(Method::POST, "/", headers([("content-type", content_type)]), r#"{"a":1}"#);
        assert_eq!(app.serve(&Ctx::background(), request).await.status, status, "{content_type:?}");
    }
    let untyped = Request::new(Method::POST, "/", headers([("content-length", "7")]), r#"{"a":1}"#);
    assert_eq!(app.serve(&Ctx::background(), untyped).await.status, 400);
    let elsewhere = Request::new(Method::POST, "/elsewhere", Headers::new(), r#"{"a":1}"#);
    assert_eq!(app.serve(&Ctx::background(), elsewhere).await.status, 404);
}
