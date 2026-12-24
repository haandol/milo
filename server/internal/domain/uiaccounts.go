package domain

import (
	"bytes"
	"cmp"
	"encoding/json"
	"slices"
	"strings"
)

// UIAccountValue is one test account of a UI test: its name in the definition and its fixture values. The
// values are local, non-secret test data, yet a report or a log never shows them: they appear there by name.
type UIAccountValue struct {
	Name     string
	Username string
	Password string
}

// AccountPlaceholder is the text that stands for an account's field in a report or a log.
func AccountPlaceholder(name, field string) string { return "[account:" + name + "." + field + "]" }

// AccountValueForms are the texts that stand for value in a report or a log: the value itself and, when it
// differs, the value as a JSON string writes it (without its quotes), the form the seed receives it in
// (AccountsJSON) and so the one a seed that echoes its input prints.
func AccountValueForms(value string) []string {
	if value == "" {
		return nil
	}
	forms := []string{value}
	if escaped := jsonStringBody(value); escaped != value {
		forms = append(forms, escaped)
	}
	return forms
}

// jsonStringBody is value as a JSON string without its quotes, HTML characters unescaped as AccountsJSON
// writes them.
func jsonStringBody(value string) string {
	var buffer bytes.Buffer
	encoder := json.NewEncoder(&buffer)
	encoder.SetEscapeHTML(false)
	// A plain string always encodes.
	_ = encoder.Encode(value)
	encoded := strings.TrimSuffix(buffer.String(), "\n")
	return encoded[1 : len(encoded)-1]
}

// WithoutAccountValues replaces every occurrence of each account's username and password in text, in each of
// its forms (AccountValueForms), with its placeholder (AccountPlaceholder). Longer values are matched first,
// so a password that holds a username is replaced whole, and a shorter value never matches inside a longer
// one. The placeholders of the accounts already in text are kept as they are, so a text replaced once is not
// changed again unless a value holds a bracket and runs into a placeholder. Equal values of two fields or
// accounts take the placeholder of the first by account name then field (password before username). The
// result does not depend on the order of accounts.
func WithoutAccountValues(text string, accounts []UIAccountValue) string {
	type value struct{ text, name, field string }
	var values []value
	var placeholders []string
	for _, account := range accounts {
		for _, form := range AccountValueForms(account.Password) {
			values = append(values, value{form, account.Name, "password"})
		}
		for _, form := range AccountValueForms(account.Username) {
			values = append(values, value{form, account.Name, "username"})
		}
		placeholders = append(placeholders, AccountPlaceholder(account.Name, "password"), AccountPlaceholder(account.Name, "username"))
	}
	if len(values) == 0 || text == "" {
		return text
	}
	slices.SortFunc(values, func(a, b value) int {
		return cmp.Or(cmp.Compare(len(b.text), len(a.text)), cmp.Compare(a.name, b.name), cmp.Compare(a.field, b.field))
	})
	// owner[i] is the occurrence that covers byte i of text, as an index into occurrences plus one; zero is
	// uncovered and kept is a placeholder already written. An occurrence of a shorter value that overlaps a
	// covered byte covers only the bytes left uncovered, so no byte of any value survives outside a
	// placeholder.
	const kept = -1
	owner := make([]int, len(text))
	for _, placeholder := range placeholders {
		for from := 0; from < len(text); {
			at := strings.Index(text[from:], placeholder)
			if at < 0 {
				break
			}
			start := from + at
			for i := start; i < start+len(placeholder); i++ {
				owner[i] = kept
			}
			from = start + len(placeholder)
		}
	}
	var occurrences []int // the value index of each occurrence
	for v, candidate := range values {
		for from := 0; from < len(text); {
			at := strings.Index(text[from:], candidate.text)
			if at < 0 {
				break
			}
			start := from + at
			end := start + len(candidate.text)
			id := 0
			for i := start; i < end; i++ {
				if owner[i] == 0 {
					if id == 0 {
						occurrences = append(occurrences, v)
						id = len(occurrences)
					}
					owner[i] = id
				}
			}
			from = start + 1
		}
	}
	if len(occurrences) == 0 {
		return text
	}
	var out strings.Builder
	for i := 0; i < len(text); {
		id := owner[i]
		if id <= 0 {
			out.WriteByte(text[i])
			i++
			continue
		}
		for i < len(text) && owner[i] == id {
			i++
		}
		v := values[occurrences[id-1]]
		out.WriteString(AccountPlaceholder(v.name, v.field))
	}
	return out.String()
}

// AccountsJSON is the input a UI test's seed command receives in MILO_UI_ACCOUNTS: a JSON array of
// {"name","username","password"} in ascending order of the account name, and [] without accounts.
func AccountsJSON(accounts []UIAccountValue) string {
	type entry struct {
		Name     string `json:"name"`
		Username string `json:"username"`
		Password string `json:"password"`
	}
	entries := make([]entry, 0, len(accounts))
	for _, account := range accounts {
		entries = append(entries, entry{account.Name, account.Username, account.Password})
	}
	slices.SortStableFunc(entries, func(a, b entry) int { return cmp.Compare(a.Name, b.Name) })
	var buffer bytes.Buffer
	encoder := json.NewEncoder(&buffer)
	encoder.SetEscapeHTML(false)
	// A slice of plain strings always encodes.
	_ = encoder.Encode(entries)
	return strings.TrimSuffix(buffer.String(), "\n")
}
