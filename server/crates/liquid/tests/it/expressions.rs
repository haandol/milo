//! The filters that evaluate an expression over each element: it is checked as the body around it is.

use liquid::{TemplateError, template_problem};

use crate::support::{assert_fails, blocked, everywhere, inputs, render};

/// Each such filter in a tag or an output, evaluating the expression.
fn uses(expression: &str) -> [String; 6] {
    [
        format!(r#"{{{{ issue.labels | where_exp: "l", "{expression}" | size }}}}"#),
        format!(r#"{{{{ issue.labels | reject_exp: "l", "{expression}" | size }}}}"#),
        format!(r#"{{{{ issue.labels | group_by_exp: "l", "{expression}" | size }}}}"#),
        format!(r#"{{% if issue.labels | has_exp: "l", "{expression}" %}}!{{% endif %}}"#),
        format!(r#"{{{{ issue.labels | find_exp: "l", "{expression}" }}}}"#),
        format!(r#"{{{{ issue.labels | find_index_exp: "l", "{expression}" }}}}"#),
    ]
}

#[test]
fn an_expression_that_reads_an_undefined_path_fails_the_body() {
    for (label, expression) in [
        ("an unknown variable", "secret.token"),
        ("an unknown field of the element", "l.unknown_field"),
        ("a property of the attempt", "attempt.unknown_field"),
        ("an unknown field of the issue", "issue.unknown_field == 'x'"),
    ] {
        for tag in uses(expression) {
            assert_fails(label, &format!("Go{tag}."), TemplateError::Render);
        }
    }
}

#[test]
fn an_expression_the_check_cannot_judge_fails_the_body() {
    for (label, body) in [
        (
            "an expression an assigned name holds",
            r#"{% assign e = "l == 'agent'" %}{{ issue.labels | where_exp: "l", e }}"#,
        ),
        ("an expression the ticket's text holds", r#"{{ issue.labels | where_exp: "l", issue.title }}"#),
        ("an element name a variable holds", r#"{{ issue.labels | where_exp: issue.title, "l == 'agent'" }}"#),
        ("no expression", r#"{{ issue.labels | find_exp: "l" }}"#),
        ("a keyword element name", r#"{{ issue.labels | where_exp: l: "x", "l == 'agent'" }}"#),
        ("an unknown field of a blocker", r#"{{ issue.blocked_by | where_exp: "b", "b.unknown_field" | size }}"#),
        (
            "a field the element lacks, under a name it shadows",
            r#"{{ issue.blocked_by | find_exp: "issue", "issue.title" }}"#,
        ),
        (
            "a property of an element of a computed list",
            r#"{{ issue.labels | sort | where_exp: "l", "l.size > 1" }}"#,
        ),
        (
            "an unknown field inside a nested expression",
            r#"{{ issue.labels | where_exp: "l", "issue.blocked_by | has_exp: 'b', 'b.unknown_field'" | size }}"#,
        ),
        ("the element name after the filter", r#"{{ issue.labels | where_exp: "l", "l == 'agent'" }}{{ l }}"#),
        (
            "the loop record in an expression outside a loop",
            r#"{{ issue.labels | find_exp: "l", "forloop.first" }}"#,
        ),
        (
            "an expression in an assignment",
            r#"{% assign hits = issue.labels | where_exp: "l", "secret.token" %}Fix {{ issue.title }}."#,
        ),
    ] {
        assert_fails(label, body, TemplateError::Render);
    }
}

#[test]
fn an_unknown_filter_in_an_expression_is_a_parse_error() {
    for (label, body) in [
        ("an unknown filter", r#"{{ issue.labels | where_exp: "l", "l | shout" }}"#),
        (
            "an unknown filter in a nested expression",
            r#"{{ issue.labels | has_exp: "l", "issue.labels | where_exp: 'm', 'm | shout'" }}"#,
        ),
    ] {
        assert_fails(label, body, TemplateError::Parse);
    }
}

#[test]
fn an_expression_the_engine_would_read_only_in_part_is_a_parse_error() {
    for (label, expression) in [
        ("an unknown filter after another value", "l, l | nope"),
        ("an unknown variable after another value", "l == 'agent', issue.unknown_field"),
        ("an unknown variable after a closing parenthesis", "l ) issue.unknown_field"),
        ("a known filter after another value", "l, l | upcase"),
    ] {
        for body in uses(expression).iter().flat_map(|tag| everywhere(tag)) {
            assert_fails(label, &body, TemplateError::Parse);
        }
    }
    let nested = r#"{{ issue.labels | has_exp: "l", "issue.labels | where_exp: 'm', 'm, m | nope'" }} Go."#;
    assert_fails("text after the value of a nested expression", nested, TemplateError::Parse);
}

#[test]
fn expressions_render_over_each_element() {
    let body = concat!(
        r#"[{{ issue.labels | where_exp: "l", "l == 'agent'" | size }}|"#,
        r#"{{ issue.labels | reject_exp: "l", "l contains 'ag'" | size }}|"#,
        r#"{{ issue.labels | find_exp: "l", "l.size > 2" }}|"#,
        r#"{{ issue.labels | find_index_exp: "l", "l == issue.state" }}|"#,
        r#"{{ issue.blocked_by | where_exp: "b", "b.state != 'Done' and b.identifier" | size }}|"#,
        r#"{{ issue.labels | group_by_exp: "l", "l.size" | size }}|"#,
        r#"{{ issue.labels | sort | where_exp: "l", "l == 'agent'" | size }}|"#,
        r#"{{ issue.labels | where_exp: "l", "issue.labels | has_exp: 'm', 'm == l'" | size }}|"#,
        r#"{{ issue.blocked_by | find_exp: "issue", "issue.state" }}]"#,
        r#"{% for x in issue.labels %} {{ issue.labels | find_index_exp: "l", "l == x and forloop.first" }}{% endfor %}"#,
        r#"{% if issue.labels | has_exp: "l", "l == 'agent' and attempt" %} Retry agent {{ attempt }}.{% endif %}"#,
    );
    let [first, retry, ticketless, _] = inputs();
    assert_eq!(template_problem(body), None);
    assert_eq!(render(body, &first).as_deref(), Ok("[1|0|agent||0|1|1|1|] 0"));
    assert_eq!(render(body, &retry).as_deref(), Ok("[1|0|agent||0|1|1|1|] 0 Retry agent 2."));
    assert_eq!(render(body, &ticketless).as_deref(), Ok("[0|0|||0|0|0|0|]"));
    let body = r#"{{ issue.blocked_by | where_exp: "b", "b.state != 'Done' and b.identifier" | size }} blocker(s)"#;
    assert_eq!(render(body, &blocked()).as_deref(), Ok("1 blocker(s)"));
}
