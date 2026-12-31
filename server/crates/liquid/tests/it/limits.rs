//! The bounds of a body and its render, and what they cost: no body may end the thread it is judged on.

use std::cell::Cell;
use std::thread;

use liquid::{TemplateError, render_work_template, template_problem};

use crate::support::{inputs, render};

/// The deepest nesting a body may have.
const NESTING: usize = 500;

#[test]
fn a_render_that_outlasts_its_time_stops_before_the_next_node() {
    let [input, ..] = inputs();
    let time = Cell::new(0);
    let clock = || {
        time.set(time.get() + 300);
        time.get()
    };
    let body = "a{{ issue.id }}b{{ issue.id }}c{{ issue.id }}d";
    assert_eq!(render_work_template(body, &input, &clock), Err(TemplateError::Render));
    time.set(0);
    assert_eq!(render_work_template("ab", &input, &clock).as_deref(), Ok("ab"));
}

#[test]
fn a_body_over_the_longest_length_is_refused() {
    assert_eq!(template_problem("x".repeat(200_000)), None);
    let problem = template_problem("x".repeat(200_001)).unwrap();
    assert!(problem.contains("구문이 올바르지 않거나"), "{problem}");
    // The length counts UTF-16 code units.
    assert_eq!(template_problem("\u{1F600}".repeat(100_000)), None);
    assert!(template_problem("\u{1F600}".repeat(100_001)).is_some());
}

#[test]
fn a_render_that_claims_too_much_memory_fails() {
    let [input, ..] = inputs();
    assert_eq!(render("{{ (1..19999999) | size }}", &input).as_deref(), Ok("19999999"));
    for body in ["{{ (1..20000001) | size }}", "{{ 'now' | date: '%99999999d' }}", "{{ (1..1e400) }}"] {
        assert_eq!(render(body, &input), Err(TemplateError::Render), "{body}");
    }
}

/// A body that does the same `times` over and ends with `then`.
fn repeated(times: usize, step: &str, then: &str) -> String {
    format!("{{% for i in (1..{times}) %}}{step}{{% endfor %}}{then}")
}

/// A list that holds itself twice over holds everything in it twice, so each step doubles what a walk of it costs.
#[test]
fn a_list_put_into_itself_ends_the_render_before_it_costs_more_than_the_limits() {
    let [input, ..] = inputs();
    let lists = "{% assign a = 'x' | split: '' %}{% assign b = 'x' | split: '' %}";
    let double = "{% assign a = a | push: a %}{% assign b = b | push: b %}";
    for then in [
        "",
        "{{ a }}",
        "{{ a | join }}",
        "{{ a | json | size }}",
        "{{ a | upcase }}",
        "{{ 1 | plus: a }}",
        "{% if a == b %}same{% endif %}",
        "{% if a contains b %}{% endif %}",
        "{{ a | where: 'size', b | size }}",
        "{{ a | sort | size }}",
        "{% cycle a: 'x' %}",
        "{% case a %}{% when b %}{% endcase %}",
    ] {
        let body = |times: usize| lists.to_owned() + &repeated(times, double, then);
        assert!(render(&body(12), &input).is_ok(), "{then}");
        assert_eq!(render(&body(60), &input), Err(TemplateError::Render), "{then}");
    }
}

#[test]
fn what_a_body_writes_counts_as_its_memory() {
    let [input, ..] = inputs();
    let text = "x".repeat(1000);
    let capture = format!("{{% capture a %}}{text}{{% endcapture %}}");
    for (body, times) in [
        ("{% capture a %}{{ a }}{{ a }}{% endcapture %}", 30),
        ("{{ a }}", 20_000),
        ("{% if true %}{% raw %}{{ a }}{% endraw %}{{ a }}{% endif %}", 20_000),
        ("{% cycle a, a %}", 20_000),
    ] {
        assert!(render(&(capture.clone() + &repeated(4, body, "")), &input).is_ok(), "{body}");
        let body = capture.clone() + &repeated(times, body, "");
        assert_eq!(render(&body, &input), Err(TemplateError::Render), "{body}");
    }
    let plain = repeated(20_000, &text, "");
    assert_eq!(render(&plain, &input), Err(TemplateError::Render));
}

/// Each line of an indented JSON text is as wide as it is deep.
#[test]
fn the_indentation_of_a_json_text_counts_as_its_memory() {
    let [input, ..] = inputs();
    let body = |width: usize| {
        let nested = repeated(300, "{% assign e = '' | split: '' %}{% assign a = e | push: a %}", "");
        format!("{{% assign a = (1..{width}) %}}{nested}{{{{ a | json: 10 | size }}}}")
    };
    assert_eq!(render(&body(10), &input).as_deref(), Ok("934333"));
    assert_eq!(render(&body(10_000), &input), Err(TemplateError::Render));
}

/// A node may ask for much, so the time is also checked between what it asks for.
#[test]
fn a_node_that_outlasts_the_time_stops_before_its_next_filter_operand_or_element() {
    let [input, ..] = inputs();
    let time = Cell::new(0);
    let clock = || {
        time.set(time.get() + 100);
        time.get()
    };
    for node in [
        "{{ 1 | plus: 1 | plus: 1 | plus: 1 | plus: 1 | plus: 1 | plus: 1 | plus: 1 | plus: 1 | plus: 1 }}",
        "{% if 1 == 2 or 1 == 2 or 1 == 2 or 1 == 2 or 1 == 2 or 1 == 2 or 1 == 2 or 1 == 2 %}{% endif %}",
        "{% case 1 %}{% when 2, 2, 2, 2, 2, 2, 2, 2, 2, 2 %}{% endcase %}",
        "{{ (1..12) | map: 'x' }}",
        "{{ (1..12) | sort: 'x' }}",
        "{{ (1..12) | where: 'x' }}",
        "{{ (1..12) | find: 'x' }}",
        "{{ (1..12) | group_by: 'x' }}",
        "{{ (1..12) | where_exp: 'x', 'x' }}",
        "{{ 1 | at_least: 1, 1, 1, 1, 1, 1 }}",
        "{{ 1 | at_most: 1, 1, 1, 1, 1, 1 }}",
    ] {
        time.set(0);
        assert_eq!(render_work_template(node, &input, &clock), Err(TemplateError::Render), "{node}");
    }
}

/// A search takes as long as the texts are, not as long as their product.
#[test]
fn a_text_almost_found_everywhere_is_searched_once() {
    let [input, ..] = inputs();
    let texts =
        repeated(20, "{% capture a %}{{ a }}{{ a }}{% endcapture %}", "{% capture b %}{{ a }}b{% endcapture %}");
    let text = format!("{{% assign a = 'a' %}}{texts}{{% capture a %}}{{{{ a }}}}{{{{ a }}}}{{% endcapture %}}");
    for (then, rendered) in [
        ("{% if a contains b %}{% else %}no{% endif %}", "no"),
        ("{{ a | remove_first: b | size }}", "2097152"),
        ("{{ a | remove_last: b | size }}", "2097152"),
        ("{{ a | split: b | size }}", "1"),
    ] {
        assert_eq!(render(&(text.clone() + then), &input).as_deref(), Ok(rendered), "{then}");
    }
}

/// What a loop's record is compared by holds the columns the loop was given, so it is made once for a whole list.
#[test]
fn a_list_is_searched_for_a_loop_record_in_one_pass() {
    let [input, ..] = inputs();
    let search = "{% if a contains tablerowloop %}found{% else %}no{% endif %}";
    let body =
        format!("{{% assign a = (1..30000) %}}{{% tablerow i in (1..1) cols: a %}}{search}{{% endtablerow %}}");
    assert_eq!(render(&body, &input).as_deref(), Ok("<td class=\"colNaN\">no</td></tr>"));
}

/// Runs a test on a thread with the stack a WebAssembly module has.
fn on_a_small_stack(test: impl FnOnce() + Send + 'static) {
    thread::Builder::new().stack_size(1 << 20).spawn(test).unwrap().join().unwrap();
}

fn wrapped(depth: usize, open: &str, inner: &str, close: &str) -> String {
    [&open.repeat(depth), inner, &close.repeat(depth)].concat()
}

/// Brackets nested so that a range stands `depth` levels deep.
fn brackets(depth: usize) -> String {
    wrapped(depth - 1, "(1..2)[", "(0..0)[0]", "]")
}

/// A form a body nests in itself, by the depth.
type Form = (&'static str, fn(usize) -> String);

const FORMS: [Form; 13] = [
    ("if", |depth| wrapped(depth, "{% if true %}", "x", "{% endif %}")),
    ("else", |depth| wrapped(depth, "{% if false %}{% else %}", "x", "{% endif %}")),
    ("unless", |depth| wrapped(depth, "{% unless false %}", "x", "{% endunless %}")),
    ("case", |depth| wrapped(depth, "{% case 1 %}{% when 1 %}", "x", "{% endcase %}")),
    ("for", |depth| wrapped(depth, "{% for i in (1..1) %}", "x", "{% endfor %}")),
    ("tablerow", |depth| wrapped(depth, "{% tablerow i in (1..1) %}", "x", "{% endtablerow %}")),
    ("capture", |depth| wrapped(depth, "{% capture c %}", "x", "{% endcapture %}")),
    ("liquid", |depth| format!("{{%{} echo 'x' %}}", " liquid".repeat(depth))),
    // The range that a bracket stands behind is a level of its own.
    ("a bracket", |depth| format!("{{{{ {} }}}}", brackets(depth))),
    ("a range", |depth| format!("{{% assign a = {} %}}", wrapped(depth, "(1..", "2", ")"))),
    ("a range's start", |depth| format!("{{% assign a = {} %}}", wrapped(depth, "(", "2", "..3)"))),
    ("brackets in tags", |depth| {
        let output = format!("{{{{ {} }}}}", brackets(depth - depth / 2));
        wrapped(depth / 2, "{% for i in (1..1) %}", &output, "{% endfor %}")
    }),
    ("an expression in tags", |depth| {
        let value = brackets(depth - depth / 2 - 1);
        let output = format!(r#"{{{{ issue.labels | where_exp: "l", "{value}" | size }}}}"#);
        wrapped(depth / 2, "{% for i in (1..1) %}", &output, "{% endfor %}")
    }),
];

#[test]
fn nesting_is_read_up_to_its_limit_and_refused_beyond_it() {
    on_a_small_stack(|| {
        let [input, ..] = inputs();
        for (form, nested) in FORMS {
            assert_eq!(template_problem(nested(NESTING)), None, "{form}");
            assert!(render(&nested(NESTING), &input).is_ok(), "{form}");
        }
        for (form, nested) in FORMS {
            assert_eq!(render(&nested(NESTING + 1), &input), Err(TemplateError::Parse), "{form}");
            for depth in [NESTING + 1, 2_000, 10_000] {
                let problem = template_problem(nested(depth)).unwrap_or_default();
                assert!(problem.contains("구문이 올바르지 않거나"), "{form} {depth}: {problem}");
            }
        }
    });
}

/// The path a filter is given is read when the filter runs, and its levels count on from the filter's.
#[test]
fn a_path_nested_too_deeply_ends_the_render() {
    on_a_small_stack(|| {
        let [input, ..] = inputs();
        let body = |tags: usize, brackets: usize| {
            let output =
                format!(r#"{{{{ issue.labels | where: "{}" | size }}}}"#, wrapped(brackets, "a[", "b", "]"));
            wrapped(tags, "{% for i in (1..1) %}", &output, "{% endfor %}")
        };
        assert_eq!(render(&body(0, NESTING), &input).as_deref(), Ok("0"));
        assert_eq!(render(&body(200, NESTING - 200), &input).as_deref(), Ok("0"));
        for (tags, brackets) in [(0, NESTING + 1), (0, 50_000), (200, NESTING - 199), (NESTING, 1)] {
            assert_eq!(render(&body(tags, brackets), &input), Err(TemplateError::Render), "{tags} {brackets}");
        }
    });
}

/// What is never closed is no deeper than what is.
#[test]
fn an_unclosed_nesting_is_refused() {
    on_a_small_stack(|| {
        for open in
            ["{% if true %}", "{% capture a %}", "{% comment %}", "{% raw %}", "{{ a[", "{{ (", "{% liquid "]
        {
            assert!(template_problem(open.repeat(200_000 / open.len())).is_some(), "{open}");
        }
    });
}

/// A body that makes a list in a list, `depth` deep, and ends with `then`.
fn deep_list(depth: usize, then: &str) -> String {
    format!(
        "{{% assign a = '' | split: '' %}}{{% for i in (2..{depth}) %}}{{% assign e = '' | split: '' %}}{{% assign a = e | push: a %}}{{% endfor %}}{then}"
    )
}

#[test]
fn a_value_nests_up_to_its_limit_and_a_deeper_one_ends_the_render() {
    on_a_small_stack(|| {
        let [input, ..] = inputs();
        let json = "{{ a | json }}";
        let brackets = "[".repeat(NESTING) + &"]".repeat(NESTING);
        assert_eq!(render(&deep_list(NESTING, json), &input), Ok(brackets));
        assert_eq!(render(&deep_list(NESTING + 1, json), &input), Err(TemplateError::Render));
        assert_eq!(render(&deep_list(100_000, json), &input), Err(TemplateError::Render));
        for (then, rendered) in [
            ("{{ a }}", ""),
            ("{{ a | join }}", ""),
            ("{{ a | json: 1 | size }}", "250999"),
            ("{% assign b = a | reverse %}{% if a == b %}same{% endif %}", "same"),
            ("{% assign b = a | reverse %}{% if a contains b %}{% else %}no{% endif %}", "no"),
            ("{{ a | uniq | size }}", "1"),
            ("{{ a | date }}", ""),
            ("{% cycle a: 'x' %}", "x"),
        ] {
            assert_eq!(render(&deep_list(NESTING, then), &input).as_deref(), Ok(rendered), "{then}");
        }
        // A walk of the deepest value may start in the deepest tag.
        let deepest =
            wrapped(NESTING, "{% for i in (1..1) %}", "{{ a | join }}{{ a | json | size }}", "{% endfor %}");
        assert_eq!(render(&deep_list(NESTING, &deepest), &input).as_deref(), Ok("1000"));
    });
}
