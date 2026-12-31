use uri::{Query, parse, parse_query, parse_request_uri};

#[test]
fn repairs_nothing_a_browser_would() {
    let url = parse("http://127.1/a/../b\\c").unwrap();
    assert_eq!((url.hostname().as_ref(), url.path().as_ref()), ("127.1", "/a/../b\\c"));
    for text in ["http://h/\ta", "http://h\\@other/", " http://h/", "http://h ost/", "http://[127.0.0.1]/"] {
        assert!(parse(text).is_err(), "{text}");
    }
}

#[test]
fn keeps_the_spelling_that_was_read() {
    for text in
        ["https://User:p%40ss@Host.Example:443/%2f/a%20b?x=%zz&y#%41", "//h?", "mailto:a@b?c", "/a/./b", "x:/a"]
    {
        assert_eq!(parse(text).unwrap().to_string(), text);
    }
    assert_eq!(parse("HTTPS://h").unwrap().to_string(), "https://h");
}

#[test]
fn changes_one_part_of_a_url() {
    let mut url = parse("https://Host:443/a%2Fb?x").unwrap();
    url.set_host("host");
    url.set_path("/c d");
    url.set_raw_query(None);
    assert_eq!(url.to_string(), "https://host/c%20d");
    url.set_raw_query(Some("y=1".to_owned()));
    assert_eq!(url.request_uri(), "/c%20d?y=1");
}

#[test]
fn takes_a_fragment_only_from_a_reference() {
    assert_eq!(parse("/a#b").unwrap().fragment(), "b");
    assert_eq!(parse_request_uri("/a#b").unwrap().path(), "/a#b");
    assert!(parse_request_uri("a").is_err() && parse_request_uri("").is_err());
}

#[test]
fn shows_no_credential_of_a_url() {
    let url = parse("https://user:secret@h/a?token=secret#f").unwrap();
    assert_eq!(format!("{url:?}"), "https://…@h/a?…#f");
    assert_eq!(format!("{:?}", url.user()), "Some(…)");
    assert!(!parse("https://user:secret@h:x/").unwrap_err().to_string().contains("secret"));
}

#[test]
fn tells_an_empty_user_from_none() {
    let is_empty = |text: &str| parse(text).unwrap().user().map(|user| user.is_empty());
    assert_eq!(is_empty("https://h/"), None);
    assert_eq!(is_empty("https://@h/"), Some(true));
    assert_eq!(is_empty("https://:@h/"), Some(true));
    assert_eq!(is_empty("https://:p@h/"), Some(false));
}

#[test]
fn orders_the_settings_of_a_query_by_name() {
    let mut query = parse_query("b=2&a=1&b=+&&c").unwrap();
    assert_eq!(query.encode(), "a=1&b=2&b=+&c=");
    query.set("b", "&");
    query.add("a", "é");
    assert_eq!(query.encode(), "a=1&a=%C3%A9&b=%26&c=");
    assert_eq!((query.get("a"), query.get("d")), (Some("1"), None));
    assert_eq!(Query::default().encode(), "");
}

#[test]
fn leaves_out_the_settings_it_cannot_read() {
    assert!(parse_query("a=1;b=2").is_err() && parse_query("a=%zz").is_err());
    let query = parse("/?a=1;b=2&c=%zz&d=4").unwrap().query();
    assert_eq!(query.iter().collect::<Vec<_>>(), [("d", "4")]);
}

#[test]
fn reads_at_most_ten_thousand_settings() {
    let settings = |count: usize| vec!["a"; count].join("&");
    assert_eq!(parse_query(&settings(10_000)).unwrap().iter().count(), 10_000);
    assert!(parse_query(&settings(10_001)).is_err());
}
