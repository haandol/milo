//! The texts a side returns, which name the accounts by placeholder. An account's value is replaced before the text it is
//! in is cut to its limit, so a cut never keeps part of a value the replacement could not find.

use domain::{UiAccountValue, account_value_forms, without_account_values};
use rt_process::ExitResult;

use super::script::SEED_LOG_BYTES;
use super::{Side, StepRun};

/// Bounds a page's text (its accessible names, its address) before its account values are replaced. The replaced text is
/// cut again to the contract's limit, which is far shorter even when every value shrinks to its placeholder, so what the
/// first cut may have split is never in what stays.
const UNTRUSTED_BYTES: usize = 256 * 1024;

// The limits of the runtime contract: the log's in bytes, the others in characters.
const LOG_BYTES: usize = 2000;
const BROWSER_CHARS: usize = 200;
const OBSERVED_CHARS: usize = 500;
const PATH_CHARS: usize = 500;

/// The start of an untrusted text. A text that is cut here also loses the start of an account value at its end, so no
/// part of a value is left that the replacement cannot find.
pub(super) fn untrusted(mut text: String, accounts: &[UiAccountValue]) -> String {
    if text.len() <= UNTRUSTED_BYTES {
        return text;
    }
    text.truncate(text.floor_char_boundary(UNTRUSTED_BYTES));
    let forms = value_forms(accounts);
    // A whole value may end in what is also a value's start. Without that end it is a part itself, so it is dropped next.
    while let Some(part) = longest_part(&forms, |form, length| text.as_bytes().ends_with(&form[..length])) {
        text.truncate(text.len() - part);
    }
    text
}

/// A text whose start was cut off, from its first whole character and without the end of an account value it may start
/// with, which the replacement could not find either.
fn without_split_start<'a>(text: &'a str, accounts: &[UiAccountValue]) -> &'a str {
    // What was left of a character that was cut is one of these.
    let mut text = text.trim_start_matches(char::REPLACEMENT_CHARACTER);
    let forms = value_forms(accounts);
    while let Some(part) =
        longest_part(&forms, |form, length| text.as_bytes().starts_with(&form[form.len() - length..]))
    {
        text = &text[part..];
    }
    text
}

/// Every text an account's values may appear as.
fn value_forms(accounts: &[UiAccountValue]) -> Vec<String> {
    let values = accounts.iter().flat_map(|account| [&account.username, &account.password]);
    values.flat_map(|value| account_value_forms(value)).collect()
}

/// The length of the longest part of a value's form, short of the whole one, for which `found` holds.
fn longest_part(forms: &[String], found: impl Fn(&[u8], usize) -> bool) -> Option<usize> {
    forms.iter().filter_map(|form| (1..form.len()).rev().find(|length| found(form.as_bytes(), *length))).max()
}

/// The tail of the command's output (the seed's, and the script's own errors) without account values. Output the script
/// already cut may start with part of one.
pub(super) fn side_log(result: &ExitResult, accounts: &[UiAccountValue]) -> String {
    let cut = result.stdout.len() >= SEED_LOG_BYTES;
    let stdout = if cut { without_split_start(&result.stdout, accounts) } else { &result.stdout };
    let text = without_account_values(&format!("{stdout}{}", result.stderr), accounts);
    text[text.ceil_char_boundary(text.len().saturating_sub(LOG_BYTES))..].to_owned()
}

/// Replaces the account values in every text of the side the browser wrote and cuts each to its limit: the browser's
/// name, each observed text and each capture's address.
pub(super) fn replace_account_values(side: &mut Side, accounts: &[UiAccountValue]) {
    let replace = |text: &mut Option<String>, chars: usize| {
        if let Some(text) = text {
            *text = without_account_values(text, accounts);
            if let Some((end, _)) = text.char_indices().nth(chars) {
                text.truncate(end);
            }
        }
    };
    replace(&mut side.browser, BROWSER_CHARS);
    for StepRun { observed, screen, .. } in side.tests.iter_mut().flat_map(|test| &mut test.steps) {
        replace(observed, OBSERVED_CHARS);
        if let Some(screen) = screen {
            replace(&mut screen.path, PATH_CHARS);
        }
    }
}
