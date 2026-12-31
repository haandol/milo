use std::io::{Read, Write};
use std::process::{Command, Stdio};

use jsjson::Value;

/// The exit status and the answers of the command for the lines, and what it says on its error output.
fn check(arguments: &[&str], lines: &[u8]) -> (Option<i32>, Vec<Value>, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_contract-check"))
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = command.stdin.take().unwrap();
    let (mut output, mut problem) = (String::new(), String::new());
    std::thread::scope(|scope| {
        // The command may end before it has read everything.
        scope.spawn(move || drop(input.write_all(lines)));
        command.stdout.take().unwrap().read_to_string(&mut output).unwrap();
        command.stderr.take().unwrap().read_to_string(&mut problem).unwrap();
    });
    let answers = output.lines().map(|line| jsjson::parse(line).unwrap()).collect();
    (command.wait().unwrap().code(), answers, problem)
}

/// The answers for instances of the contract, `(name, value as JSON)`.
fn judged(contract: &str, instances: &[(&str, &str)]) -> Vec<Value> {
    let lines: String =
        instances.iter().map(|(name, value)| format!("{{\"name\":\"{name}\",\"value\":{value}}}\n")).collect();
    let (status, answers, problem) = check(&["-contract", contract], lines.as_bytes());
    assert_eq!((status, problem.as_str()), (Some(0), ""));
    assert_eq!(answers.len(), instances.len());
    answers
}

fn allowed(answer: &Value) -> bool {
    let ok = answer.member("ok").as_bool().unwrap();
    assert_eq!(answer.member("error").is_undefined(), ok, "{answer:?}");
    ok
}

#[test]
fn each_line_is_judged_by_the_document_it_names() {
    let probe = |version| {
        let revision = "a".repeat(40);
        format!(r#"{{"version":{version},"expectedRevision":"{revision}","operation":"probe"}}"#)
    };
    let answers = judged(
        "runtime",
        &[("runtimeControl", &probe(1)), ("runtimeControl", &probe(2)), ("noSuchDocument", &probe(1))],
    );
    assert_eq!(answers.iter().map(allowed).collect::<Vec<_>>(), [true, false, false]);
}

/// JavaScript writes a lone surrogate as an escape no UTF-8 text can hold; the contract counts UTF-16 units.
#[test]
fn text_is_read_as_javascript_writes_it() {
    let token = |text: &str| format!(r#"{{"token":"{text}"}}"#);
    let answers = judged(
        "http/auth",
        &[
            ("sessionRequest", &token(r"\ud800")),
            ("sessionRequest", &token(&"😀".repeat(4096))),
            ("sessionRequest", &token(&"😀".repeat(4097))),
            ("sessionRequest", "null"),
            // A number past the largest there is, which must not count as the null it would be written as.
            ("sessionRequest", r#"{"token":1e999}"#),
        ],
    );
    assert_eq!(answers.iter().map(allowed).collect::<Vec<_>>(), [true, true, false, false, false]);
}

#[test]
fn a_record_is_answered_as_its_type_writes_it() {
    let user = |rest: &str| {
        format!(
            r#"{{"id":"u","projectId":"installation","revision":1,"createdAt":1,"updatedAt":1,"operator":false,"name":"U"{rest}}}"#
        )
    };
    let answers = judged(
        "store",
        &[
            ("users", &user(r#","enabled":true"#)),
            ("users", &user("")),
            ("users", &user(r#","enabled":true,"token":"x""#)),
            ("User", &user(r#","enabled":true"#)),
            ("users", &user(r#","enabled":true"#).replace(r#""U""#, r#""\ud800""#)),
        ],
    );
    assert_eq!(answers.iter().map(allowed).collect::<Vec<_>>(), [true, false, false, false, true]);
    let written = answers[0].member("value");
    assert_eq!(written.member("name").as_js(), Some("U".as_ref()));
    assert_eq!(written.as_object().unwrap().len(), 8);
    assert!(answers[1..4].iter().all(|answer| answer.member("value").is_undefined()));
    // A lone surrogate is no text; the type reads it as the replacement character, which is no change of the record.
    assert_eq!(answers[4].member("value").member("name").as_js(), Some("\u{fffd}".as_ref()));
}

#[test]
fn a_definition_is_answered_with_what_was_read_or_its_problems() {
    let answers = judged(
        "definition",
        &[
            ("product", r#""---\npolling:\n  interval_ms: 5\nunknown_key: 1\n---\nWork on {{ issue.title }}.\n""#),
            ("product", r#""Plain text.""#),
            ("factory", r#""---\n- a list\n---\n""#),
            ("product", "1"),
            ("release", r#""Plain text.""#),
        ],
    );
    assert_eq!(answers.iter().map(allowed).collect::<Vec<_>>(), [true, true, false, false, false]);
    let read = |index: usize, member: &str| answers[index].member("value").member(member).clone();
    assert_eq!(read(0, "body"), Value::from("Work on {{ issue.title }}."));
    assert!(read(0, "definition").member("polling").as_object().is_some());
    assert_eq!(
        (read(0, "ignored"), read(0, "adjusted").as_array().map(<[_]>::len)),
        (["unknown_key"].into(), Some(1))
    );
    // Both lists are there when they are empty.
    assert_eq!((read(1, "ignored"), read(1, "adjusted")), (Value::Array(vec![]), Value::Array(vec![])));
    assert!(answers[2].member("value").as_array().is_some_and(|problems| !problems.is_empty()));
}

#[test]
fn what_is_no_request_ends_the_command_after_the_answers_before_it() {
    let good = r#"{"name":"runtimeControl","value":1}"#;
    for bad in ["", "not json", "[]", r#"{"name":"runtimeControl"}"#, r#"{"name":1,"value":1}"#] {
        let (status, answers, problem) = check(&[], format!("{good}\n{bad}\n{good}\n").as_bytes());
        assert_eq!((status, answers.len()), (Some(2), 1), "{bad}");
        assert!(!problem.is_empty(), "{bad}");
    }
    // The last line needs no end.
    let (status, answers, _) = check(&[], good.as_bytes());
    assert_eq!((status, answers.len()), (Some(0), 1));
}

#[test]
fn a_line_over_the_limit_is_refused() {
    let (status, answers, problem) = check(&[], &vec![b' '; 64 * 1024 * 1024 + 2]);
    assert_eq!((status, answers.len()), (Some(2), 0));
    assert!(!problem.is_empty());
}

#[test]
fn only_a_known_contract_is_taken() {
    for arguments in [&["-contract", "other"][..], &["-contract"], &["runtime"], &["-c", "runtime"]] {
        let (status, answers, problem) = check(arguments, b"{\"name\":\"x\",\"value\":1}\n");
        assert_eq!((status, answers.len()), (Some(2), 0), "{arguments:?}");
        assert!(!problem.is_empty(), "{arguments:?}");
    }
    for arguments in [&["--contract", "http/auth"][..], &["-contract=http/auth"]] {
        assert_eq!(check(arguments, b"").0, Some(0), "{arguments:?}");
    }
}
