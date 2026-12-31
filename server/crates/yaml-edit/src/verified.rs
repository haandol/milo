use std::sync::LazyLock;

use cstore::{DevelopmentCheck, FactoryCheckVerification, FactoryCheckVerificationReason, FactoryGoal, Nullable};
use jsjson::JsStr;
use profile_domain::parse_definition;
use regex::Regex;

use crate::node::{Content, Node, Pair, Scalar, add_comment};
use crate::{Unsupported, composer, parser, printer};

/// The longest check name in a comment, in UTF-16 code units.
const NAME_MAX: usize = 200;

/// The `MILO.md` Milo proposes from a verified draft: the draft as written, with `checks` replaced by the checks that
/// passed, each with the kind and the time limit the draft declared, and a comment above it that names each excluded
/// check with its reason. When none passed the list is empty, so that no unverified check is inherited either.
///
/// None when the draft is no valid definition, when its front matter has YAML the editor does not print or is nested
/// deeper than about 100 levels, and when the result does not read back as exactly the draft with those checks: a
/// definition that would differ in anything else is never proposed.
pub fn verified_definition(
    text: &str,
    passed: &[DevelopmentCheck],
    excluded: &[FactoryCheckVerification],
) -> Option<String> {
    let mut expected = parse_definition(text, FactoryGoal::Product).ok()?;
    let candidate = edited(text, passed, excluded).ok()?;
    let proposed = parse_definition(&candidate, FactoryGoal::Product).ok()?;
    // An empty list is how a definition writes no checks: it reads as cleared.
    expected.definition.checks = match passed {
        [] => Nullable::Null,
        _ => Nullable::Value(passed.iter().map(domain::registered_check).collect()),
    };
    (proposed == expected).then_some(candidate)
}

/// The definition with its checks replaced, before it is read back.
fn edited(
    text: &str,
    passed: &[DevelopmentCheck],
    excluded: &[FactoryCheckVerification],
) -> Result<String, Unsupported> {
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text).replace("\r\n", "\n");
    let (front, rest) = match text.strip_prefix("---\n") {
        Some(text) => text.split_once("\n---").ok_or(Unsupported)?,
        None => ("", &*format!("\n{text}")),
    };
    let mut document = composer::compose(parser::parse(front)?)?;
    let Content::Map { pairs, .. } = &mut document.root.content else { return Err(Unsupported) };
    let checks = sequence(passed.iter().map(check).collect(), false);
    let is_checks =
        |key: &Node| matches!(&key.content, Content::Scalar(Scalar::Text { value, .. }) if *value == "checks");
    let index = pairs.iter().position(|pair| is_checks(&pair.key)).unwrap_or_else(|| {
        pairs.push(Pair { key: Node::text("checks"), value: None });
        pairs.len() - 1
    });
    let pair = pairs.get_mut(index).ok_or(Unsupported)?;
    pair.value = Some(checks);
    add_comment(&mut pair.key.comment_before, &exclusions(excluded, passed.is_empty()));
    Ok(format!("---\n{}---{rest}", printer::print(&document)))
}

/// A registered check as an entry of `checks`.
fn check(check: &DevelopmentCheck) -> Node {
    let text = |value: &str| Node::text(value);
    let command = sequence(check.command.iter().map(|part| text(part)).collect(), true);
    let mut members = vec![("name", text(&check.name)), ("command", command)];
    members.extend(check.kind.map(|kind| ("kind", text(kind.as_str()))));
    members.extend(check.timeout_ms.map(|limit| ("timeoutMs", Node::number(limit))));
    let pairs = members.into_iter().map(|(key, value)| Pair { key: text(key), value: Some(value) });
    Node::new(Content::Map { pairs: pairs.collect(), is_flow: false })
}

fn sequence(items: Vec<Node>, is_flow: bool) -> Node {
    Node::new(Content::Sequence { items, is_flow })
}

/// The comment above the checks, which names those that are not registered; empty when there are none.
fn exclusions(excluded: &[FactoryCheckVerification], is_none_passed: bool) -> String {
    if excluded.is_empty() {
        return String::new();
    }
    let mut comment = String::from(" Milo가 기준선 커밋의 격리 환경에서 확인해 통과한 검사만 등록했습니다.");
    if is_none_passed {
        comment.push_str("\n 통과한 검사가 없어 등록한 검사가 없습니다(검사 없음).");
    }
    comment.push_str("\n 제외한 검사:");
    for check in excluded {
        let reason = check.reason.unwrap_or(FactoryCheckVerificationReason::Failed);
        let label = factory::check_exclusion_label(reason);
        comment.push_str(&format!("\n - {}: {label}", comment_text(&check.name)));
    }
    comment
}

/// An untrusted check name as a part of one line of a comment.
fn comment_text(name: &str) -> String {
    static CONTROLS: LazyLock<Regex> = LazyLock::new(|| js::ascii_pattern(r"[\p{Cc}\x{2028}\x{2029}]+"));
    let line = CONTROLS.replace_all(name, " ");
    js::prefix_utf16(JsStr::new(&line).trim(), NAME_MAX).well_formed().into_owned()
}
