use std::ops::Range;

use cstore::{
    Source, TicketReviewScenario, TicketReviewScenarioBehavior, TicketReviewSection, TicketTicketReviewStatus,
};
use domain::scenario_verification_label;
use jsjson::{JsStr, JsString};

use super::payload::{Shown, read_payload};
use super::review::{ItemKey, QUESTIONS_MAX, SCENARIOS_MAX, item_lines, shown_line};
use crate::text::{is_space, join_lines, one_line, replace};

/// The first line of the one ticket review section Milo keeps at the end of a ticket's body.
pub const SECTION_START: &str = "Milo 티켓 리뷰 · 자동 작성";
/// The last line of the ticket review section.
pub const SECTION_END: &str = "Milo 티켓 리뷰 끝";

const SECTION_NOTE: &str = "이 구역은 Milo가 관리합니다. 고칠 내용은 구역 밖 본문에 적어 주세요.";

// The names of a section's fields.
const FIELD_STATUS: &str = "판정";
const FIELD_MISSING: &str = "빠진 항목";
const FIELD_QUESTION: &str = "질문";
const FIELD_PAYLOAD: &str = "리뷰 기록";
const FIELD_SEAL: &str = "리뷰한 내용";

const fn status_label(status: TicketTicketReviewStatus) -> &'static str {
    match status {
        TicketTicketReviewStatus::Passed => "통과",
        TicketTicketReviewStatus::Failed => "보완 필요",
    }
}

const fn source_label(source: Source) -> &'static str {
    match source {
        Source::Request => "명시",
        Source::Supplemented => "보완",
    }
}

const fn behavior_label(behavior: TicketReviewScenarioBehavior) -> &'static str {
    match behavior {
        TicketReviewScenarioBehavior::Changed => "바뀌는 동작",
        TicketReviewScenarioBehavior::Preserved => "유지되는 동작",
    }
}

/// A line as it reads once the tracker's Markdown marks, a leading `-` or `+` bullet and spacing are set aside: how the
/// markers of Milo's section are found again, whichever way a tracker kept the text.
pub fn plain_line(line: &str) -> String {
    one_line(without_bullet(&line.replace(['\\', '*', '_', '#', '>', '`', '~'], "")))
}

fn without_bullet(line: &str) -> &str {
    let bullet = line.trim_start_matches(is_space).strip_prefix(['-', '+']);
    bullet.filter(|text| text.starts_with(is_space)).unwrap_or(line)
}

/// A line of a body, without its line ending, and where it lies in the body, its line ending included.
struct BodyLine<'a> {
    text: &'a str,
    range: Range<usize>,
}

/// The lines of a body: each runs to a line feed, a carriage return and line feed, or the end. Text that runs into a
/// carriage return without a line feed is no line.
fn body_lines(body: &str) -> Vec<BodyLine<'_>> {
    let mut lines = Vec::new();
    let mut start = 0;
    while start < body.len() {
        let rest = &body[start..];
        let (text, ending) = rest.split_at(rest.find(['\r', '\n']).unwrap_or(rest.len()));
        let (is_line, ending_length) = match ending.as_bytes() {
            [b'\r', b'\n', ..] => (true, 2),
            [b'\r', ..] => (false, 1),
            _ => (true, ending.len().min(1)),
        };
        let end = start + text.len() + ending_length;
        if is_line {
            lines.push(BodyLine { text, range: start..end });
        }
        start = end;
    }
    lines
}

/// Where the review sections of a body lie: each from a line that reads as the start marker through the next line that
/// reads as the end marker. Every such block is Milo's section, a copy a person pasted too. A start marker with no end
/// of its own opens none, whether nothing ends after it or another start marker comes first, as when a person pastes a
/// start line above Milo's section; the text after it stays the person's.
fn section_ranges(body: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut open = None;
    for line in body_lines(body) {
        let plain = plain_line(line.text);
        if plain == SECTION_START {
            open = Some(line.range.start);
        } else if plain == SECTION_END
            && let Some(start) = open.take()
        {
            ranges.push(start..line.range.end);
        }
    }
    ranges
}

/// The body with its review sections cut out, and whether the last one ran to its end, white space aside.
fn cut_sections(body: &JsStr) -> (JsString, bool) {
    // A lone surrogate and the character that stands for it have the same byte length, so the offsets hold in both.
    let ranges = section_ranges(&body.well_formed());
    let mut kept = JsString::new();
    let mut from = 0;
    for range in &ranges {
        kept.push_str(body.slice_bytes(from, range.start));
        from = range.end;
    }
    let rest = body.slice_bytes(from, body.byte_len());
    kept.push_str(rest);
    (kept, !ranges.is_empty() && rest.trim().is_empty())
}

/// A ticket body without Milo's review sections, its line endings unified to line feeds and its trailing white space
/// dropped: the person's text that is reviewed and taken in as work.
pub fn without_section(body: impl AsRef<JsStr>) -> JsString {
    let (kept, _) = cut_sections(body.as_ref());
    replace(&kept, "\r\n", "\n").trim_end().to_owned()
}

/// The body with the section as its one ticket review section at the end. The person's text is kept as it is, its line
/// endings and spacing included; only every earlier section and the blank line Milo put before its own go. The section
/// takes the body's line ending: CRLF when the body has one anywhere.
pub fn with_section(body: impl AsRef<JsStr>, section: impl AsRef<JsStr>) -> JsString {
    let body = body.as_ref();
    let (line_ending, blank_line) = if body.contains("\r\n") { ("\r\n", "\r\n\r\n") } else { ("\n", "\n\n") };
    let (kept, at_end) = cut_sections(body);
    let mut kept: &JsStr = &kept;
    if at_end {
        while let Some(shorter) = kept.strip_suffix(" ").or_else(|| kept.strip_suffix("\t")) {
            kept = shorter;
        }
        kept = kept.strip_suffix(blank_line).unwrap_or(kept);
    }
    let mut written = JsString::new();
    if !kept.trim().is_empty() {
        written.push_str(kept);
        written.push_str(blank_line);
    }
    written.push_str(replace(section.as_ref(), "\n", line_ending));
    written
}

/// The lines a review shows, on the ticket's comment and in its section: the verdict, what is missing, each item as
/// stated or supplemented, each required scenario with its check method, and the questions. The scenarios and questions
/// beyond ten are counted, and every text is one bounded line.
pub fn review_lines(shown: &Shown) -> Vec<JsString> {
    let Shown { status, record } = shown;
    let mut lines = vec![format!("- {FIELD_STATUS}: {}", status_label(*status)).into()];
    if !record.missing.is_empty() {
        let names: Vec<&str> = record.missing.iter().map(|item| ItemKey::from(*item).label()).collect();
        lines.push(format!("- {FIELD_MISSING}: {}", names.join(", ")).into());
    }
    lines.extend(item_lines(&record.items));
    for (index, scenario) in record.scenarios.iter().take(SCENARIOS_MAX).enumerate() {
        lines.extend(scenario_lines(index + 1, scenario));
    }
    if let Some(cut @ 1..) = record.scenarios.len().checked_sub(SCENARIOS_MAX) {
        lines.push(format!("- 나머지 필수 시나리오 {cut}개는 생략했습니다.").into());
    }
    for question in record.questions.iter().take(QUESTIONS_MAX) {
        lines.push(shown_line(&format!("- {FIELD_QUESTION}: "), question));
    }
    if let Some(cut @ 1..) = record.questions.len().checked_sub(QUESTIONS_MAX) {
        lines.push(format!("- 나머지 질문 {cut}개는 생략했습니다.").into());
    }
    lines
}

fn scenario_lines(number: usize, scenario: &TicketReviewScenario) -> [JsString; 4] {
    let source = source_label(scenario.source);
    let marks = match scenario.behavior {
        Some(behavior) => format!("{source} · {}", behavior_label(behavior)),
        None => source.to_owned(),
    };
    let check = &scenario.verification;
    let check_label = scenario_verification_label(check.kind);
    [
        shown_line(&format!("- 필수 시나리오 {number} ({marks}): "), &scenario.criterion),
        shown_line("  - 입력: ", &scenario.input),
        shown_line("  - 기대 결과: ", &scenario.expected_outcome),
        shown_line(&format!("  - 검사 방법 ({}): {check_label} — ", source_label(check.source)), &check.detail),
    ]
}

/// The ticket review section Milo keeps at the end of a ticket's body, Markdown that reads as plain lines too: the
/// markers in bold, the note, the review's lines, its machine-readable record when there is one, and its seal.
pub fn section(shown: &Shown, seal: &str, payload: Option<&str>) -> JsString {
    let mut lines: Vec<JsString> =
        vec![format!("**{SECTION_START}**").into(), "".into(), SECTION_NOTE.into(), "".into()];
    lines.extend(review_lines(shown));
    lines.extend(payload.map(|payload| format!("- {FIELD_PAYLOAD}: {payload}").into()));
    lines.extend([format!("- {FIELD_SEAL}: {seal}").into(), "".into(), format!("**{SECTION_END}**").into()]);
    join_lines(&lines)
}

/// The review a ticket body's section records. Milo keeps its section last, so the last one is read; it needs a verdict
/// and a seal of 16 to 64 lowercase hexadecimal digits, and a later line of a field overrides an earlier one. None when
/// there is no such section.
///
/// The machine-readable record is kept only when it reads as one and the section shows exactly what Milo writes for it:
/// a section whose shown items or scenarios a person edited is no basis for recovering a review.
pub fn read_section(body: impl AsRef<JsStr>) -> Option<TicketReviewSection> {
    let body = body.as_ref().well_formed();
    let text = &body[section_ranges(&body).pop()?];
    let (mut status, mut seal, mut payload) = (None, None, None);
    for line in text.lines() {
        let plain = plain_line(line);
        let Some((name, value)) = field(&plain) else { continue };
        match name {
            FIELD_STATUS => {
                status =
                    TicketTicketReviewStatus::ALL.iter().copied().find(|status| status_label(*status) == value);
            }
            FIELD_SEAL => seal = is_seal(value).then(|| value.to_owned()),
            // The record is read from the line as written, since its alphabet holds Markdown marks. A tracker that
            // escaped them added backslashes only.
            FIELD_PAYLOAD => payload = payload_token(&line.replace('\\', "")).map(str::to_owned),
            _ => {}
        }
    }
    let (status, seal) = (status?, seal?);
    let payload = payload.filter(|payload| {
        read_payload(status, payload).is_some_and(|record| {
            let written = section(&Shown { status, record }, &seal, Some(payload));
            plain_lines(&written.well_formed()).eq(plain_lines(text))
        })
    });
    Some(TicketReviewSection { payload, seal, status })
}

/// The lines of a section as they read whichever way a tracker kept its Markdown, blank lines left out.
fn plain_lines(text: &str) -> impl Iterator<Item = String> {
    text.lines().map(plain_line).filter(|line| !line.is_empty())
}

/// Splits a plain line at the first `: ` after at least one character.
fn field(line: &str) -> Option<(&str, &str)> {
    let first = line.chars().next()?.len_utf8();
    let colon = first + line[first..].find(": ")?;
    Some((&line[..colon], &line[colon + 2..]))
}

fn is_seal(value: &str) -> bool {
    (16..=64).contains(&value.len()) && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// The record in a section line, as `/리뷰 기록:\s*`?([A-Za-z0-9_-]+)`?\s*$/` finds it.
fn payload_token(line: &str) -> Option<&str> {
    let name = format!("{FIELD_PAYLOAD}:");
    line.match_indices(&name).find_map(|(at, name)| token_to_the_end(&line[at + name.len()..]))
}

fn token_to_the_end(text: &str) -> Option<&str> {
    let text = text.trim_matches(is_space);
    let text = text.strip_prefix('`').unwrap_or(text);
    let token = text.strip_suffix('`').unwrap_or(text);
    let is_token = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-');
    (!token.is_empty() && token.bytes().all(is_token)).then_some(token)
}
