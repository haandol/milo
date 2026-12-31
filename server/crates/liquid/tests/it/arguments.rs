//! Everything a tag, an output or a filter is given is read whole, or the body does not parse.

use liquid::{TemplateError, template_problem};

use crate::support::{assert_fails, everywhere, inputs, render};

#[test]
fn an_unknown_filter_in_a_tags_argument_is_a_parse_error() {
    for (label, tag) in [
        ("a cycle candidate", r#"{% cycle "a" | shout, "b" %}"#),
        ("a later cycle candidate", r#"{% cycle "a", issue.title | shout %}"#),
        ("a cycle candidate after its group", r#"{% cycle "g": "a" | shout, "b" %}"#),
        ("a cycle candidate with arguments", r#"{% cycle "a" | shout: issue.title, "b" %}"#),
        ("a case value", r#"{% case issue.title | shout %}{% when "a" %}A{% endcase %}"#),
        ("a when value", r#"{% case issue.title %}{% when "a" | shout %}A{% endcase %}"#),
        ("a later when value", r#"{% case issue.title %}{% when "a", "b" | shout %}A{% endcase %}"#),
        ("a loop collection", "{% for x in issue.labels | shout %}{{ x }}{% endfor %}"),
        ("a loop option", "{% for x in issue.labels limit: 1 | shout %}{{ x }}{% endfor %}"),
        ("a table row collection", "{% tablerow x in issue.labels | shout %}{{ x }}{% endtablerow %}"),
        ("a table row option", "{% tablerow x in issue.labels cols: 1 | shout %}{{ x }}{% endtablerow %}"),
        ("an increment name", "{% increment counter | shout %}"),
        ("a decrement name", "{% decrement counter | shout %}"),
        ("an echo", "{% echo issue.title | shout %}"),
        ("an assignment", "{% assign x = issue.title | shout %}{{ x }}"),
        ("an elsif condition", "{% if false %}{% elsif issue.title | shout %}y{% endif %}"),
        ("an unless condition", "{% unless issue.title | shout %}y{% endunless %}"),
        ("a cycle in a liquid tag", "{% liquid\ncycle \"a\" | shout\n%}"),
        ("a when in a liquid tag", "{% liquid\ncase issue.title\nwhen \"a\" | shout\necho \"A\"\nendcase\n%}"),
        ("an output after another value", r#"{{ "a", issue.title | shout }}"#),
        ("an inherited property of the filter table", "{{ issue.title | constructor }}"),
        ("an inherited property in a cycle candidate", r#"{% cycle "a" | toString, "b" %}"#),
    ] {
        for body in everywhere(tag) {
            assert_fails(label, &body, TemplateError::Parse);
        }
    }
}

#[test]
fn an_argument_the_engine_would_skip_is_a_parse_error() {
    for (label, tag) in [
        ("a value after an output", "{{ issue.title, issue.unknown_field }}"),
        ("text after a closing parenthesis", "{{ issue.title ) issue.unknown_field }}"),
        ("a value after an assignment", "{% assign x = issue.title, issue.unknown_field %}{{ x }}"),
        ("a value after a condition", "{% if issue.title, issue.unknown_field %}y{% endif %}"),
        ("a value after an echo", "{% echo issue.title, issue.unknown_field %}"),
        ("a value after a case", r#"{% case issue.title, issue.unknown_field %}{% when "a" %}A{% endcase %}"#),
        ("text after a when value", r#"{% case issue.title %}{% when "a" junk %}A{% endcase %}"#),
        ("a when separator without a value", r#"{% case issue.title %}{% when "a", %}A{% endcase %}"#),
        ("a when after the else", "{% case issue.title %}{% else %}E{% when issue.unknown_field %}W{% endcase %}"),
        ("a second else of a case", "{% case issue.title %}{% else %}E{% else %}F{% endcase %}"),
        (
            "content before the first when",
            r#"{% case issue.title %}{{ issue.unknown_field }}{% when "a" %}A{% endcase %}"#,
        ),
        ("text between cycle candidates", r#"{% cycle "a" ) issue.unknown_field, "b" %}"#),
        ("text after a loop collection", "{% for x in issue.labels, junk %}{{ x }}{% endfor %}"),
        ("an unknown loop option", "{% for x in issue.labels step: 2 %}{{ x }}{% endfor %}"),
        ("a loop option without its value", "{% for x in issue.labels limit %}{{ x }}{% endfor %}"),
        ("a value of a loop flag", "{% for x in issue.labels reversed: 1 %}{{ x }}{% endfor %}"),
        (
            "an option a table row does not take",
            "{% tablerow x in issue.labels reversed %}{{ x }}{% endtablerow %}",
        ),
        ("a second counter name", "{% increment counter other %}"),
        ("a counter path", "{% increment issue.title %}"),
        ("a counter without a name", "{% decrement %}"),
        ("text after a capture name", "{% capture x junk %}a{% endcapture %}{{ x }}"),
        ("text after an end tag", "{% unless false %}a{% endunless junk %}"),
        ("text after an else", "{% case issue.title %}{% else junk %}E{% endcase %}"),
        ("text after a break", "{% for x in issue.labels %}{% break junk %}{% endfor %}"),
        ("text after a comment tag", "{% comment junk %}x{% endcomment %}"),
        ("text after a raw tag", "{% raw junk %}x{% endraw %}"),
        ("text after a line of a liquid tag", "{% liquid\nfor x in issue.labels, junk\necho x\nendfor\n%}"),
    ] {
        for body in everywhere(tag) {
            assert_fails(label, &body, TemplateError::Parse);
        }
    }
}

#[test]
fn every_tag_form_whose_arguments_are_read_whole_renders() {
    let body = concat!(
        r#"{% cycle "a", "b" %}{% cycle "a", "b" %}|"#,
        r#"{% cycle "g": "x" | upcase, issue.identifier %}|"#,
        r#"{% case issue.title %} {% when "x", "Fix the order lookup" or "y" %}hit{% else %}miss{% endcase %}|"#,
        "{% for x in issue.labels limit: 1, offset: 0 reversed %}{{ x }}{% else %}none{% endfor %}|",
        "{% for i in (1..3) offset: attempt %}{{ i }}{% endfor %}|",
        "{% tablerow x in issue.labels cols: 2 limit: 1 offset: 0 %}{{ x }}{% endtablerow %}|",
        "{% increment n %}{% increment n %}{% decrement m %}|",
        r#"{% capture "k" %}v{% endcapture %}{{ k }}|"#,
        "{% liquid\nassign y = issue.title | upcase\necho y\n%}|",
        "{%- if attempt -%} retry {%- endif -%}|",
        "{% comment %}{{ anything | shout }}{% endcomment %}",
        "{% raw %}{{ issue.unknown_field | shout }}{% endraw %}",
        "{% # an inline note %}",
    );
    let [ticketed, _, _, retry] = inputs();
    assert_eq!(template_problem(body), None);
    let row = r#"<tr class="row1"><td class="col1">agent</td></tr>"#;
    let rest = "01-1|v|FIX THE ORDER LOOKUP";
    let raw = "{{ issue.unknown_field | shout }}";
    assert_eq!(render(body, &ticketed), Ok(format!("ab|X|hit|agent|123|{row}|{rest}||{raw}")));
    assert_eq!(render(body, &retry), Ok(format!("ab|X|hit|none|23||{rest}|retry|{raw}")));
}
