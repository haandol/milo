//! A body reads only paths that the template's variables or its own names define, wherever they stand.

use liquid::{TemplateError, template_problem};

use crate::support::{assert_fails, blocked, inputs, render};

#[test]
fn a_body_that_reads_an_undefined_path_fails_whatever_the_values() {
    for (label, body) in [
        ("a property of a field that is always null", "{{ issue.branch_name.unknown_field }}"),
        ("a property of the attempt", "Work{{ attempt.unknown_field }}."),
        ("a property of the state", "In {{ issue.state.unknown_field }}."),
        ("a property of a number", "{{ issue.priority.size }}"),
        ("a property of a text other than its size", "{{ issue.title.first }}"),
        ("an unknown property of a list", "{{ issue.labels.unknown_field }}"),
        ("an unknown field of a blocker", "{{ issue.blocked_by.first.unknown_field }}"),
        (
            "an unknown field of a blocker in a loop",
            "{% for b in issue.blocked_by %}{{ b.unknown_field }}{% endfor %}",
        ),
        ("a property of a label in a loop", "{% for l in issue.labels %}{{ l.unknown_field }}{% endfor %}"),
        ("a branch never taken", "{% if false %}{{ issue.unknown_field }}{% endif %}Go."),
        (
            "a branch taken only for some tickets",
            "{% if issue.labels.size > 0 %}{{ issue.unknown_field }}{% endif %}Go.",
        ),
        ("a property of an assigned field", "{% assign b = issue.branch_name %}{{ b.unknown_field }}"),
        (
            "a name assigned only on later rounds",
            "{% if attempt %}{% assign note = 'Retry' %}{% endif %}{{ note }}",
        ),
        ("a loop variable after its loop", "{% for l in issue.labels %}{% endfor %}{{ l }}"),
        ("the loop record outside a loop", "{{ forloop.index }}"),
        (
            "an unknown property of the loop record",
            "{% for l in issue.labels %}{{ forloop.parentloop }}{% endfor %}",
        ),
        ("a field named by a value", "{{ issue[issue.title] }}"),
        ("a list indexed by text", "{{ issue.labels[issue.title] }}"),
        ("a top-level variable", "{{ ticket }}"),
        ("a default filter", "{{ issue.unknown_field | default: 'x' }}"),
        ("an unless condition", "{% unless issue.unknown_field %}a{% endunless %}"),
        ("a comparison", "{% if issue.unknown_field == 'x' %}a{% endif %}"),
        ("a case", "{% case issue.unknown_field %}{% when 1 %}a{% endcase %}"),
        ("a when value", "{% case issue.title %}{% when issue.unknown_field %}a{% endcase %}"),
        ("a loop collection", "{% for x in issue.unknown_field %}{{ x }}{% endfor %}"),
        ("a loop limit", "{% for x in issue.labels limit: issue.unknown_field %}{{ x }}{% endfor %}"),
        ("a table row", "{% tablerow x in issue.unknown_field %}{{ x }}{% endtablerow %}"),
        ("an assignment", "{% assign x = issue.unknown_field %}{{ x }}"),
        ("a capture", "{% capture x %}{{ issue.unknown_field }}{% endcapture %}{{ x }}"),
        ("an echo", "{% echo issue.unknown_field %}"),
        ("a liquid tag", "{% liquid\necho issue.unknown_field\n%}"),
        ("a cycle", r#"{% for l in issue.labels %}{% cycle issue.unknown_field, "b" %}{% endfor %}"#),
        ("a filter argument", "{{ issue.title | append: issue.unknown_field }}"),
        ("a bracket", "{{ issue['unknown_field'] }}"),
        ("a range bound", "{% for i in (1..issue.unknown_field) %}{{ i }}{% endfor %}"),
    ] {
        assert_fails(label, body, TemplateError::Render);
    }
}

#[test]
fn a_defined_path_of_an_empty_or_absent_value_renders_as_nothing() {
    let body = concat!(
        "[{{ issue.labels.first }}|{{ issue.labels.last }}|{{ issue.labels[0] }}|{{ issue.labels[-1] }}|",
        "{{ issue.labels[3] }}|{{ issue.labels.size }}|{{ issue.labels.first.size }}|{{ issue.state.size }}|",
        "{{ issue.blocked_by.first.identifier }}|{{ issue.blocked_by.size }}]",
        "{% if issue.labels.first %} Labelled {{ issue.labels.first }}.{% endif %}",
        "{% if issue.blocked_by.first %} Blocked.{% endif %}",
        "{% for b in issue.blocked_by %} After {{ b.identifier }} ({{ b.state }}).{% endfor %} Go.",
    );
    let [ticketed, _, ticketless, _] = inputs();
    assert_eq!(template_problem(body), None);
    assert_eq!(render(body, &ticketless).as_deref(), Ok("[|||||0||||0] Go."));
    assert_eq!(render(body, &ticketed).as_deref(), Ok("[agent|agent|agent|agent||1|5|11||0] Labelled agent. Go."));
    let body = "{% for b in issue.blocked_by %}After {{ b.identifier }} ({{ b.state }}).{% endfor %}";
    assert_eq!(render(body, &blocked()).as_deref(), Ok("After ABC-2 (In Review)."));
}

#[test]
fn a_body_reads_its_own_names_a_loop_record_in_its_loop_and_a_name_every_branch_assigns() {
    let body = concat!(
        "{% if attempt %}{% assign note = 'Retry' %}{% else %}{% assign note = 'First' %}{% endif %}{{ note }}.",
        "{% assign shout = issue.title | upcase %} {{ shout }}.",
        "{% capture key %}{{ issue.identifier }}{% endcapture %} {{ key | size }}.",
        "{% for l in issue.labels %} {{ forloop.index }}:{{ l }}:{{ l.size }}{% endfor %}",
        "{% for i in (1..attempt) %} {{ issue.labels[i] }}{% endfor %}",
    );
    let [first, retry, ..] = inputs();
    assert_eq!(template_problem(body), None);
    assert_eq!(render(body, &first).as_deref(), Ok("First. FIX THE ORDER LOOKUP. 5. 1:agent:5"));
    assert_eq!(render(body, &retry).as_deref(), Ok("Retry. FIX THE ORDER LOOKUP. 5. 1:agent:5  "));
    let computed = "{% assign shout = issue.title | upcase %}{{ shout.size }}";
    assert_eq!(render(computed, &first), Err(TemplateError::Render));
}

#[test]
fn a_problem_never_echoes_the_body() {
    for body in [
        "{% if %}secret-value",
        r#"{{ issue.labels | where_exp: "l", "secret-value.token" }}"#,
        "{{ issue.branch_name.secret-value }}",
        r#"{% cycle "secret-value" | shout, "b" %}"#,
        "{% for x in issue.labels secret-value: 1 %}{% endfor %}",
    ] {
        let problem = template_problem(body).unwrap();
        assert!(!problem.contains("secret-value"), "{body}: {problem}");
    }
}
