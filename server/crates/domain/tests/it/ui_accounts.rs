use domain::{UiAccountValue, account_placeholder, account_value_forms, accounts_json, without_account_values};
use jsjson::obj;

fn account(name: &str, username: &str, password: &str) -> UiAccountValue {
    UiAccountValue { name: name.to_owned(), username: username.to_owned(), password: password.to_owned() }
}

#[test]
fn longer_values_are_replaced_first_whatever_the_order_of_the_accounts() {
    let member = account("member", "member@example.test", "member@example.test-pass");
    let admin = account("admin", "admin", "pass");
    let text = "seeded member@example.test with member@example.test-pass; admin logs in as admin with pass";
    let want = "seeded [account:member.username] with [account:member.password]; [account:admin.username] logs in as [account:admin.username] with [account:admin.password]";
    assert_eq!(without_account_values(text, &[member.clone(), admin.clone()]), want);
    assert_eq!(without_account_values(text, &[admin, member]), want);
}

#[test]
fn no_byte_of_an_overlapping_value_is_left() {
    // The username ends inside the password: the password is replaced whole, and the username's bytes before it are
    // replaced too, so neither value survives in part.
    let accounts = [account("member", "zzsecret", "secretpass")];
    let got = without_account_values("zzsecretpass and zzsecret", &accounts);
    assert_eq!(got, "[account:member.username][account:member.password] and [account:member.username]");
}

#[test]
fn a_value_covered_in_its_middle_is_replaced_on_both_sides() {
    let accounts = [account("a", "xxLONGERxx", "longLONGERlong"), account("b", "gLONGERl", "나LONGER나")];
    let got = without_account_values("longLONGERlong xxLONGERxx 가나LONGER나다 gLONGERl", &accounts);
    assert_eq!(got, "[account:a.password] [account:a.username] 가[account:b.password]다 [account:b.username]");
    let nested = [account("a", "bcdefg", "abcdefgh"), account("b", "cde", "xabcdefghx")];
    assert_eq!(
        without_account_values("abcdefgh bcdefg cde", &nested),
        "[account:a.password] [account:a.username] [account:b.username]"
    );
}

#[test]
fn a_value_never_matches_inside_a_placeholder() {
    // "account" and "password" are inside the placeholder text itself.
    let accounts = [account("member", "account", "password-1")];
    assert_eq!(
        without_account_values("account password-1", &accounts),
        "[account:member.username] [account:member.password]"
    );
}

#[test]
fn a_text_it_replaced_stays_as_it_is() {
    // The values occur inside the placeholders themselves: the account's name, "account", "password".
    let cases = [
        vec![account("admin", "admin", "password")],
        vec![account("member", "account", "username")],
        vec![account("admin", "admin", "pa\"ss"), account("a", "a", "count")],
    ];
    for accounts in &cases {
        let text =
            format!("login {} with {}; {}", accounts[0].username, accounts[0].password, accounts_json(accounts));
        let once = without_account_values(&text, accounts);
        assert_ne!(once, text);
        assert_eq!(without_account_values(&once, accounts), once);
    }
    assert_eq!(
        without_account_values("login admin with password", &cases[0]),
        "login [account:admin.username] with [account:admin.password]"
    );
}

#[test]
fn a_value_is_replaced_as_the_seeds_json_writes_it() {
    let member = account("member", "m\"e\\m\u{2028}", "pa\"ss\\w0rd");
    let accounts = [member.clone()];
    let text = format!("seeding {} as {}", accounts_json(&accounts), member.username);
    let got = without_account_values(&text, &accounts);
    for form in [account_value_forms(&member.username), account_value_forms(&member.password)].concat() {
        assert!(!got.contains(&form), "{got:?} keeps {form:?}");
    }
    let username = account_placeholder("member", "username");
    let echoed =
        got.strip_prefix("seeding ").and_then(|text| text.strip_suffix(&format!(" as {username}"))).unwrap();
    let account = obj! {
        "name" => "member", "username" => username, "password" => account_placeholder("member", "password"),
    };
    assert_eq!(jsjson::parse(echoed).unwrap(), [account].into(), "the echoed input is no longer the seed's JSON");
}

#[test]
fn a_text_without_values_is_kept() {
    assert_eq!(without_account_values("nothing here", &[]), "nothing here");
    assert_eq!(
        without_account_values("nothing here", &[account("member", "someone", "local-pass")]),
        "nothing here"
    );
    assert_eq!(without_account_values("nothing here", &[account("member", "", "")]), "nothing here");
    assert_eq!(without_account_values("", &[account("member", "someone", "local-pass")]), "");
}

#[test]
fn the_seed_receives_the_accounts_in_name_order() {
    let accounts = [account("member", "m@example.test", "<m&>"), account("admin", "a@example.test", "a\u{2029}\n")];
    assert_eq!(
        accounts_json(&accounts),
        r#"[{"name":"admin","username":"a@example.test","password":"a\u2029\n"},{"name":"member","username":"m@example.test","password":"<m&>"}]"#
    );
    assert_eq!(accounts_json(&[]), "[]");
}

#[test]
fn a_log_of_an_account_shows_only_its_name() {
    let shown = format!("{:?}", account("member", "someone", "local-pass"));
    assert!(shown.contains("member") && !shown.contains("someone") && !shown.contains("local-pass"));
}
