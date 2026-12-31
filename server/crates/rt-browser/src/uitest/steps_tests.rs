use super::steps::{path_of, same_path, test_id_selector};

#[test]
fn an_address_is_told_within_the_application_only_at_its_own_origin() {
    let origin = "http://127.0.0.1:3000";
    for (url, shown) in [
        ("http://127.0.0.1:3000", "/"),
        ("http://127.0.0.1:3000/", "/"),
        ("http://127.0.0.1:3000/orders?page=2#last", "/orders?page=2#last"),
        ("http://127.0.0.1:3000?page=2", "/?page=2"),
        ("http://127.0.0.1:30001/orders", "http://127.0.0.1:30001/orders"),
        ("https://127.0.0.1:3000/orders", "https://127.0.0.1:3000/orders"),
        ("about:blank", "about:blank"),
        ("", ""),
    ] {
        assert_eq!(path_of(url.to_owned(), origin), shown, "{url}");
    }
}

#[test]
fn a_route_names_an_address_with_the_query_and_fragment_it_has() {
    for (route, shown, same) in [
        ("/orders", "/orders", true),
        ("/orders", "/orders?page=2#last", true),
        ("/orders?page=2", "/orders?page=2#last", true),
        ("/orders#last", "/orders?page=2#last", true),
        ("/orders?page=2#last", "/orders?page=2#last", true),
        ("/orders?page=2", "/orders", false),
        ("/orders?page=2", "/orders?page=20", false),
        ("/orders#last", "/orders#first", false),
        ("/orders", "/orders/", false),
        ("/orders", "/order", false),
        ("/orders#a?b", "/orders#a?b", true),
        ("/orders?b", "/orders#a?b", false),
    ] {
        assert_eq!(same_path(route, shown), same, "{route} for {shown}");
    }
}

#[test]
fn a_test_id_stays_within_its_selectors_quotes() {
    assert_eq!(test_id_selector("save"), r#"[data-testid="save"]"#);
    assert_eq!(test_id_selector(r#"a"] *, [b="\"#), r#"[data-testid="a\"] *, [b=\"\\"]"#);
}
