use std::fmt;

use jsjson::{Value, obj};

/// One test account of a UI test: its name in the definition and its fixture values. The values are local, non-secret
/// test data, yet a report or a log never shows them: they appear there by name.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct UiAccountValue {
    pub name: String,
    pub username: String,
    pub password: String,
}

impl fmt::Debug for UiAccountValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UiAccountValue").field("name", &self.name).finish_non_exhaustive()
    }
}

/// The text that stands for an account's field, `username` or `password`, in a report or a log.
pub fn account_placeholder(name: &str, field: &str) -> String {
    format!("[account:{name}.{field}]")
}

/// The texts that stand for the value in a report or a log: the value itself and, when it differs, the value as a JSON
/// string writes it (without its quotes), the form the seed receives it in ([`accounts_json`]) and so the one a seed that
/// echoes its input prints. An empty value has none.
pub fn account_value_forms(value: &str) -> Vec<String> {
    if value.is_empty() {
        return Vec::new();
    }
    let quoted = seed_json(value.into());
    let escaped = quoted.strip_prefix('"').and_then(|text| text.strip_suffix('"')).unwrap_or(&quoted);
    let mut forms = vec![value.to_owned()];
    if escaped != value {
        forms.push(escaped.to_owned());
    }
    forms
}

/// The input a UI test's seed command receives in `MILO_UI_ACCOUNTS`: a JSON array of `{"name","username","password"}`
/// in ascending order of the account name, and `[]` without accounts.
pub fn accounts_json(accounts: &[UiAccountValue]) -> String {
    let mut ordered: Vec<&UiAccountValue> = accounts.iter().collect();
    ordered.sort_by_key(|account| &account.name);
    seed_json(
        ordered
            .into_iter()
            .map(|account| {
                obj! { "name" => &account.name, "username" => &account.username, "password" => &account.password }
            })
            .collect(),
    )
}

/// The value as the seed's JSON writes it: U+2028 and U+2029 are escaped too, so the text has no line separator of any
/// kind.
fn seed_json(value: Value) -> String {
    value.to_json().replace('\u{2028}', r"\u2028").replace('\u{2029}', r"\u2029")
}

/// A form of an account's value and the field it stands for.
struct Form<'a> {
    text: String,
    name: &'a str,
    field: &'static str,
}

/// What stands for a byte of a text.
#[derive(Clone, Copy, PartialEq)]
enum Cover {
    /// The byte itself.
    Uncovered,
    /// The byte itself, as part of a placeholder already written.
    Placeholder,
    /// The placeholder of the value whose occurrence of this number the byte belongs to.
    Value(usize),
}

/// Replaces every occurrence of each account's username and password in the text, in each of its forms
/// ([`account_value_forms`]), with its placeholder ([`account_placeholder`]). Longer values are matched first, so a
/// password that holds a username is replaced whole, and a shorter value never matches inside a longer one. The
/// placeholders of the accounts already in the text are kept as they are, so a text replaced once is not changed again
/// unless a value holds a bracket and runs into a placeholder. Equal values of two fields or accounts take the placeholder
/// of the first by account name, then field (password before username). The result does not depend on the order of the
/// accounts.
pub fn without_account_values(text: &str, accounts: &[UiAccountValue]) -> String {
    let mut covers = vec![Cover::Uncovered; text.len()];
    for account in accounts {
        for field in ["password", "username"] {
            let placeholder = account_placeholder(&account.name, field);
            for (start, _) in text.match_indices(&placeholder) {
                covers[start..start + placeholder.len()].fill(Cover::Placeholder);
            }
        }
    }
    let forms = value_forms(accounts);
    // The form of each occurrence. An occurrence that overlaps a longer value covers only the bytes left uncovered, so no
    // byte of any value survives outside a placeholder.
    let mut occurrences: Vec<&Form> = Vec::new();
    for form in &forms {
        for start in occurrences_of(text, &form.text) {
            let covered = &mut covers[start..start + form.text.len()];
            if covered.contains(&Cover::Uncovered) {
                for cover in covered.iter_mut().filter(|cover| **cover == Cover::Uncovered) {
                    *cover = Cover::Value(occurrences.len());
                }
                occurrences.push(form);
            }
        }
    }
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    for run in covers.chunk_by(|a, b| a == b) {
        // Placeholders and values are found whole, so a run starts and ends between characters.
        let end = start + run.len();
        match run[0] {
            Cover::Value(occurrence) => {
                let form = occurrences[occurrence];
                out.push_str(&account_placeholder(form.name, form.field));
            }
            Cover::Uncovered | Cover::Placeholder => out.push_str(&text[start..end]),
        }
        start = end;
    }
    out
}

/// The forms of every value: the longest first, then by account name and field.
fn value_forms(accounts: &[UiAccountValue]) -> Vec<Form<'_>> {
    let mut forms = Vec::new();
    for account in accounts {
        for (field, value) in [("password", &account.password), ("username", &account.username)] {
            forms.extend(account_value_forms(value).into_iter().map(|text| Form {
                text,
                name: &account.name,
                field,
            }));
        }
    }
    forms.sort_by(|a, b| {
        b.text.len().cmp(&a.text.len()).then_with(|| a.name.cmp(b.name)).then_with(|| a.field.cmp(b.field))
    });
    forms
}

/// Where the needle, which is not empty, occurs in the text, overlapping occurrences included.
fn occurrences_of<'a>(text: &'a str, needle: &'a str) -> impl Iterator<Item = usize> {
    let step = needle.chars().next().map_or(1, char::len_utf8);
    let mut from = 0;
    std::iter::from_fn(move || {
        let start = from + text.get(from..)?.find(needle)?;
        from = start + step;
        Some(start)
    })
}
