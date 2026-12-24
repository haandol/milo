package domain

import (
	"encoding/json"
	"slices"
	"strings"
	"testing"
)

func TestWithoutAccountValuesReplacesLongerValuesFirstWhateverTheAccountOrder(t *testing.T) {
	t.Parallel()
	member := UIAccountValue{Name: "member", Username: "member@example.test", Password: "member@example.test-pass"}
	admin := UIAccountValue{Name: "admin", Username: "admin", Password: "pass"}
	text := "seeded member@example.test with member@example.test-pass; admin logs in as admin with pass"
	want := "seeded [account:member.username] with [account:member.password]; [account:admin.username] logs in as [account:admin.username] with [account:admin.password]"
	for _, accounts := range [][]UIAccountValue{{member, admin}, {admin, member}} {
		got := WithoutAccountValues(text, accounts)
		if got != want {
			t.Fatalf("accounts %v:\n got %q\nwant %q", accounts, got, want)
		}
	}
}

func TestWithoutAccountValuesLeavesNoByteOfAnOverlappingValue(t *testing.T) {
	t.Parallel()
	// The username ends inside the password: the password is replaced whole, and the username's bytes before
	// it are replaced too, so neither value survives in part.
	accounts := []UIAccountValue{{Name: "member", Username: "zzsecret", Password: "secretpass"}}
	got := WithoutAccountValues("zzsecretpass and zzsecret", accounts)
	for _, value := range []string{"zzsecret", "secretpass", "secret"} {
		if strings.Contains(got, value) {
			t.Fatalf("%q kept %q", got, value)
		}
	}
	if !strings.Contains(got, "[account:member.password]") || !strings.Contains(got, "[account:member.username]") {
		t.Fatalf("%q lacks a placeholder", got)
	}
}

func TestWithoutAccountValuesNeverMatchesInsideAPlaceholder(t *testing.T) {
	t.Parallel()
	// "account" and "password" are inside the placeholder text itself.
	accounts := []UIAccountValue{{Name: "member", Username: "account", Password: "password-1"}}
	got := WithoutAccountValues("account password-1", accounts)
	if want := "[account:member.username] [account:member.password]"; got != want {
		t.Fatalf("got %q, want %q", got, want)
	}
}

func TestWithoutAccountValuesLeavesATextItReplacedAsItIs(t *testing.T) {
	t.Parallel()
	// The values occur inside the placeholders themselves: the account's name, "account", "password".
	cases := [][]UIAccountValue{
		{{Name: "admin", Username: "admin", Password: "password"}},
		{{Name: "member", Username: "account", Password: "username"}},
		{{Name: "admin", Username: "admin", Password: "pa\"ss"}, {Name: "a", Username: "a", Password: "count"}},
	}
	for _, accounts := range cases {
		text := "login " + accounts[0].Username + " with " + accounts[0].Password + "; " + AccountsJSON(accounts)
		once := WithoutAccountValues(text, accounts)
		if twice := WithoutAccountValues(once, accounts); twice != once {
			t.Fatalf("accounts %v:\n once %q\ntwice %q", accounts, once, twice)
		}
	}
	accounts := cases[0]
	once := WithoutAccountValues("login admin with password", accounts)
	if want := "login [account:admin.username] with [account:admin.password]"; once != want {
		t.Fatalf("got %q, want %q", once, want)
	}
}

func TestWithoutAccountValuesReplacesAValueAsTheSeedsJSONWritesIt(t *testing.T) {
	t.Parallel()
	member := UIAccountValue{Name: "member", Username: `m"e\m`, Password: `pa"ss\w0rd`}
	echoed := AccountsJSON([]UIAccountValue{member})
	got := WithoutAccountValues("seeding "+echoed+" as "+member.Username, []UIAccountValue{member})
	for _, form := range append(AccountValueForms(member.Username), AccountValueForms(member.Password)...) {
		if strings.Contains(got, form) {
			t.Fatalf("%q keeps %q", got, form)
		}
	}
	for _, field := range []string{"username", "password"} {
		if !strings.Contains(got, AccountPlaceholder("member", field)) {
			t.Fatalf("%q lacks the %s placeholder", got, field)
		}
	}
	var decoded []map[string]string
	if err := json.Unmarshal([]byte(strings.TrimPrefix(strings.TrimSuffix(got, " as [account:member.username]"), "seeding ")), &decoded); err != nil {
		t.Fatalf("the echoed input is no longer JSON: %q, %v", got, err)
	}
	if decoded[0]["password"] != "[account:member.password]" || decoded[0]["username"] != "[account:member.username]" {
		t.Fatalf("the echoed input became %v", decoded)
	}
}

func TestWithoutAccountValuesKeepsTextWithoutValues(t *testing.T) {
	t.Parallel()
	if got := WithoutAccountValues("nothing here", nil); got != "nothing here" {
		t.Fatalf("got %q", got)
	}
	accounts := []UIAccountValue{{Name: "member", Username: "someone", Password: "local-pass"}}
	if got := WithoutAccountValues("nothing here", accounts); got != "nothing here" {
		t.Fatalf("got %q", got)
	}
}

func TestAccountsJSONIsTheAccountsInNameOrder(t *testing.T) {
	t.Parallel()
	got := AccountsJSON([]UIAccountValue{
		{Name: "member", Username: "m@example.test", Password: "<m&>"},
		{Name: "admin", Username: "a@example.test", Password: "a-pass"},
	})
	var decoded []map[string]string
	if err := json.Unmarshal([]byte(got), &decoded); err != nil {
		t.Fatalf("%q is not JSON: %v", got, err)
	}
	want := []map[string]string{
		{"name": "admin", "username": "a@example.test", "password": "a-pass"},
		{"name": "member", "username": "m@example.test", "password": "<m&>"},
	}
	if !slices.EqualFunc(decoded, want, func(a, b map[string]string) bool {
		return len(a) == len(b) && a["name"] == b["name"] && a["username"] == b["username"] && a["password"] == b["password"]
	}) {
		t.Fatalf("got %s", got)
	}
	if got := AccountsJSON(nil); got != "[]" {
		t.Fatalf("no accounts gave %q", got)
	}
}
