//! What a body renders to.

use liquid::{TemplateError, TemplateInput, template_problem};

use crate::support::{NOW, assert_fails, inputs, issue, render};

#[test]
fn a_body_renders_the_issue_and_the_attempt() {
    let body = concat!(
        "{{ issue.identifier }} {{ issue.title }} [{% for l in issue.labels %}{{ l }}{% endfor %}]",
        "{% if attempt %} retry {{ attempt }}{% endif %}",
    );
    let [first, retry, ..] = inputs();
    assert_eq!(render(body, &first).as_deref(), Ok("ABC-7 Fix the order lookup [agent]"));
    assert_eq!(render(body, &retry).as_deref(), Ok("ABC-7 Fix the order lookup [agent] retry 2"));
}

#[test]
fn a_body_without_template_syntax_renders_as_itself() {
    assert_eq!(render("Keep the contract.", &inputs()[0]).as_deref(), Ok("Keep the contract."));
    assert_eq!(template_problem("plain text"), None);
}

#[test]
fn a_body_that_is_no_strict_template_fails() {
    for (label, body, error) in [
        ("an unknown variable", "{{ issue.secret }}", TemplateError::Render),
        ("a prototype property", "{{ issue.title.constructor }}", TemplateError::Render),
        ("an unknown filter", "{{ issue.title | upcase_all }}", TemplateError::Parse),
        ("a file include", "{% include '/etc/passwd' %}", TemplateError::Parse),
        ("a render of another template", "{% render 'x' %}", TemplateError::Parse),
        ("a layout", "{% layout 'x' %}", TemplateError::Parse),
        ("a block of a layout", "{% block x %}{% endblock %}", TemplateError::Parse),
    ] {
        assert_fails(label, body, error);
    }
}

#[test]
fn a_date_filter_reads_the_callers_clock() {
    let input = TemplateInput { issue: issue(), attempt: None };
    assert_eq!(NOW / 1000, 1_796_540_889);
    assert_eq!(render("{{ 'now' | date: '%s' }}", &input).as_deref(), Ok("1796540889"));
    assert_eq!(render("{{ 'today' | date: '%Y-%m-%d', '+09:00' }}", &input).as_deref(), Ok("2026-12-06"));
}

/// An offset is a sign, two digits of hours and two of minutes or none, with a colon only between the two.
#[test]
fn a_time_zone_is_a_name_or_a_whole_offset() {
    let [input, ..] = inputs();
    let body = |zone: &str| format!("{{{{ '2026-11-20T10:00:00Z' | date: '%H:%M', '{zone}' }}}}");
    for (zone, time) in
        [("+09:00", "19:00"), ("+0930", "19:30"), ("+09", "19:00"), ("-03:30", "06:30"), ("Asia/Seoul", "19:00")]
    {
        assert_eq!(render(&body(zone), &input).as_deref(), Ok(time), "{zone}");
    }
    for zone in ["+:09", "+0:9", "+09:", "+:0900", "+0:900", "+090:0", "+0900:", "+09::00", "09:00", "+9", "+24:00"]
    {
        assert_eq!(render(&body(zone), &input), Err(TemplateError::Render), "{zone}");
    }
}

/// A character beyond the first 65,536 is two code units, and it is whole again wherever its two halves meet.
#[test]
fn a_character_that_was_parted_is_whole_when_its_halves_meet() {
    let [input, ..] = inputs();
    for (body, rendered) in [
        ("{{ '😀 HI' | capitalize }}", "😀 hi"),
        ("{{ '😀' | split: '' | join: '' }}", "😀"),
        ("{{ '😀' | split: '' }}", "😀"),
        ("{{ '😀' | first }}{{ '😀' | last }}", "😀"),
        ("{{ '😀' | first | append: 'x' | size }}", "2"),
        ("{% assign low = '😀' | last %}{{ '😀' | first | append: low | url_encode }}", "%F0%9F%98%80"),
        (
            "{% capture a %}{{ '😀' | first }}{{ '😀' | last }}{% endcapture %}{% if a == '😀' %}same{% endif %}",
            "same",
        ),
        ("{% assign a = '😀' | capitalize %}{% if a == '😀' %}same{% endif %}", "same"),
        // A list writes its elements one after the other, for a filter of texts too.
        ("{{ '😀' | split: '' | url_encode }}", "%F0%9F%98%80"),
        ("{{ '😀' | split: '' | base64_encode }}", "8J+YgA=="),
        (
            "{% assign a = '😀' | sha256 %}{% assign b = '😀' | split: '' | sha256 %}{% if a == b %}same{% endif %}",
            "same",
        ),
        ("{{ '😀' | first }}", "\u{FFFD}"),
    ] {
        assert_eq!(render(body, &input).as_deref(), Ok(rendered), "{body}");
    }
}

#[test]
fn an_escaped_replacement_character_is_decoded_as_any_other() {
    let [input, ..] = inputs();
    assert_eq!(render("{{ 'a%EF%BF%BDb%20c' | url_decode }}", &input).as_deref(), Ok("a\u{FFFD}b c"));
    for text in ["%FF", "%EF%BF", "%", "%zz", "a%2"] {
        let body = format!("{{{{ '{text}' | url_decode }}}}");
        assert_eq!(render(&body, &input), Err(TemplateError::Render), "{text}");
    }
}

/// Its choice is random, so only what it chooses from is stated.
#[test]
fn a_sample_is_made_of_the_values_it_is_taken_from() {
    let [input, ..] = inputs();
    for (body, sorted) in [
        ("{{ 'abc' | split: '' | sample: 3 | sort | join: '' }}", "abc"),
        ("{{ 'abc' | sample: 3 | sort | join: '' }}", "abc"),
        ("{{ 'aaa' | split: '' | sample }}", "a"),
        ("{{ 'aaa' | sample: 1 }}", "a"),
        ("{{ issue.blocked_by | sample }}", ""),
        ("{{ issue.branch_name | sample: 2 | size }}", "0"),
        ("{{ 'abc' | split: '' | sample: 2 | size }}", "2"),
    ] {
        assert_eq!(render(body, &input).as_deref(), Ok(sorted), "{body}");
    }
}

#[test]
fn a_loop_goes_on_where_the_last_one_of_its_name_stopped() {
    let body = concat!(
        "{% for i in (1..6) limit: 2 %}{{ i }}{% endfor %}|",
        "{% for i in (1..6) limit: 2 offset: continue %}{{ i }}{% endfor %}|",
        "{% for i in (1..6) offset: continue %}{{ i }}{% endfor %}",
    );
    assert_eq!(render(body, &inputs()[0]).as_deref(), Ok("12|34|56"));
}

#[test]
fn a_block_that_ends_or_goes_on_out_of_place_is_a_parse_error() {
    for body in [
        "{% endif %}",
        "{% else %}",
        "{% if attempt %}",
        "{% if attempt %}{% endfor %}",
        "{% if attempt %}{% else %}{% else %}{% endif %}",
        "{% if attempt %}{% else %}{% elsif attempt %}{% endif %}",
        "{% unless attempt %}{% else %}{% elsif attempt %}{% endunless %}",
        "{% unless attempt %}{% when 1 %}{% endunless %}",
        "{% for l in issue.labels %}{% else %}{% else %}{% endfor %}",
        "{% tablerow l in issue.labels %}{% else %}{% endtablerow %}",
        "{% case attempt %}text{% when 1 %}{% endcase %}",
        "{% case attempt %}{{ attempt }}{% when 1 %}{% endcase %}",
        "{% case attempt %}{% else %}{% when 1 %}{% endcase %}",
        "{% case attempt %}{% elsif 1 %}{% endcase %}",
        "{% if attempt %}{% liquid endif %}",
        "{% liquid if attempt %}{% endif %}",
        "{% comment %}{% endraw %}",
        "{% raw %}{% endcomment %}",
        "{% endraw %}",
    ] {
        assert_fails("a block out of place", body, TemplateError::Parse);
    }
}

/// A `break` or a `continue` outside a `for` ends the nodes around it; a `tablerow` goes on to its next cell.
#[test]
fn a_loop_is_left_only_by_the_tags_that_leave_it() {
    let [input, ..] = inputs();
    for (body, rendered) in [
        (
            "{% for i in (1..5) %}{% if i == 2 %}{% continue %}{% endif %}{% if i == 4 %}{% break %}{% endif %}{{ i }}{% endfor %}.",
            "13.",
        ),
        ("a{% break %}b", "a"),
        ("a{% if true %}b{% continue %}c{% endif %}d", "ab"),
        (
            "{% for r in (1..2) %}{% tablerow i in (1..2) %}{{ i }}{% break %}x{% endtablerow %}y{% endfor %}z",
            r#"<tr class="row1"><td class="col1">1</td><td class="col2">2</td></tr>z"#,
        ),
    ] {
        assert_eq!(render(body, &input).as_deref(), Ok(rendered), "{body}");
    }
}
