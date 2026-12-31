//! The recorded behaviour of the ticket rules for fixed inputs.
//!
//! The recording also holds texts with lone surrogates. A stored review holds none, since each becomes U+FFFD where a
//! text enters a record, so those are compared as well-formed texts.

use std::sync::LazyLock;

use cruntime::TicketReviewOutput;
use cstore::{TicketReviewItems, TicketReviewSection, TicketSnapshot, TicketTicketReviewStatus};
use jsjson::{JsStr, JsString, Object, Value};
use workscope::ticket::*;

use crate::recorded::decode;

static RECORDED: LazyLock<Value> =
    LazyLock::new(|| jsjson::parse(include_str!("../../../testdata/ticket/javascript.json")).unwrap());

fn entries(rule: &str) -> &'static [Value] {
    let entries = RECORDED.member(rule).as_array().unwrap();
    assert!(!entries.is_empty(), "no entry of {rule}");
    entries
}

/// The entries of a rule that are pairs of an input and its answer.
fn pairs(rule: &str) -> impl Iterator<Item = (&'static Value, &'static Value)> {
    entries(rule).iter().map(|entry| match entry.as_array() {
        Some([input, answer]) => (input, answer),
        _ => panic!("no pair: {entry:?}"),
    })
}

fn js(value: &Value) -> &JsStr {
    value.as_js().unwrap()
}

fn record(value: &Value) -> Option<PayloadRecord> {
    value.as_object().map(|record| PayloadRecord {
        items: decode(record.member("items")),
        scenarios: decode(record.member("scenarios")),
        missing: decode(record.member("missing")),
        questions: decode(record.member("questions")),
    })
}

#[test]
fn every_name_and_label_list_compares_as_recorded() {
    for (name, normal) in pairs("names") {
        assert_eq!(domain::normalize_name(&decode::<String>(name)), decode::<String>(normal), "{name:?}");
    }
    for (labels, normal) in pairs("labels") {
        assert_eq!(normalize_labels(&decode::<Vec<String>>(labels)), decode::<Vec<String>>(normal), "{labels:?}");
    }
}

#[test]
fn every_pair_of_tickets_is_ordered_as_recorded() {
    let tickets: Vec<Option<TicketSnapshot>> = entries("tickets")
        .iter()
        .map(|ticket| {
            ticket.as_object().map(|ticket| TicketSnapshot {
                priority: ticket.number("priority"),
                created_at: ticket.number("createdAt"),
                identifier: ticket.string("identifier").map(|text| text.well_formed().into_owned()),
                ..Default::default()
            })
        })
        .collect();
    for entry in entries("order") {
        let [first, second, sign] = decode::<[f64; 3]>(entry);
        let (first, second) = (first as usize, second as usize);
        let order = compare_work_priority(tickets[first].as_ref(), tickets[second].as_ref());
        assert_eq!(f64::from(order as i8), sign, "{first} {second}");
    }
}

#[test]
fn every_report_gives_the_recorded_items() {
    for entry in entries("items") {
        let report: TicketReviewOutput = decode(entry.member("output"));
        assert_eq!(review_items(Some(&report)), (decode(entry.member("items")), decode(entry.member("missing"))));
        assert_eq!(Some(report_readable(Some(&report))), entry.member("readable").as_bool());
    }
}

#[test]
fn every_text_is_shown_and_read_plain_as_recorded() {
    for (text, shown) in pairs("texts") {
        assert_eq!(review_text(&decode::<String>(text)), js(shown), "{text:?}");
    }
    for (line, plain) in pairs("plain") {
        assert_eq!(js(plain), &plain_line(&decode::<String>(line)), "{line:?}");
    }
}

#[test]
fn every_request_gets_the_recorded_review_items() {
    for entry in entries("requests") {
        let items: Option<TicketReviewItems> = decode(entry.member("items"));
        let body: String = decode(entry.member("body"));
        assert_eq!(request_with_review(&body, items.as_ref()), js(entry.member("out")));
    }
}

#[test]
fn every_review_is_shown_carried_and_read_back_as_recorded() {
    for entry in entries("shown") {
        let review = entry.member("review");
        let shown = Shown {
            status: decode(review.member("status")),
            record: PayloadRecord {
                items: decode(review.member("items")),
                scenarios: decode(review.member("scenarios")),
                missing: decode(review.member("missing")),
                questions: decode(review.member("questions")),
            },
        };
        let has_lone_surrogate = review.member("items").as_object().is_some_and(states_lone_surrogate);
        let expected = |text: &Value| -> JsString {
            if has_lone_surrogate { js(text).well_formed().into() } else { js(text).to_owned() }
        };
        let lines: Vec<JsString> = entry.member("lines").as_array().unwrap().iter().map(expected).collect();
        assert_eq!(review_lines(&shown), lines);

        let recorded_payload: Option<String> = decode(entry.member("payload"));
        let written_payload = payload(&shown.record);
        if has_lone_surrogate {
            assert_eq!(read_payload(shown.status, &written_payload.unwrap()), Some(shown.record.clone()));
        } else {
            assert_eq!(written_payload, recorded_payload);
        }
        let seal: String = decode(entry.member("seal"));
        let written = section(&shown, &seal, recorded_payload.as_deref());
        assert_eq!(written, expected(entry.member("section")));

        let read: Option<TicketReviewSection> = decode(entry.member("read"));
        assert_eq!(read_section(with_section("Body.", js(entry.member("section")))), read);
        if let Some(line) = recorded_payload {
            let opposite = match shown.status {
                TicketTicketReviewStatus::Passed => TicketTicketReviewStatus::Failed,
                TicketTicketReviewStatus::Failed => TicketTicketReviewStatus::Passed,
            };
            assert_eq!(read_payload(shown.status, &line), record(entry.member("record")));
            assert_eq!(read_payload(opposite, &line), record(entry.member("contradicted")));
        }
    }
}

fn states_lone_surrogate(items: &Object) -> bool {
    items.values().any(|item| item.member("text").as_js().is_some_and(JsStr::has_lone_surrogate))
}

#[test]
fn every_body_loses_takes_and_reads_its_sections_as_recorded() {
    let section_of = |index: usize| js(entries("shown")[index].member("section"));
    for (index, entry) in entries("bodies").iter().enumerate() {
        let body = js(entry.member("body"));
        assert_eq!(without_section(body), js(entry.member("without")), "{index}");
        assert_eq!(with_section(body, section_of(0)), js(entry.member("withPassed")), "{index}");
        assert_eq!(with_section(body, section_of(1)), js(entry.member("withFailed")), "{index}");
        assert_eq!(read_section(body), decode(entry.member("read")), "{index}");
    }
}

#[test]
fn every_machine_readable_line_is_read_as_recorded_or_not_at_all() {
    for (index, entry) in entries("payloads").iter().enumerate() {
        let line: String = decode(entry.member("payload"));
        assert_eq!(read_payload(decode(entry.member("status")), &line), record(entry.member("record")), "{index}");
    }
}
