//! `contract-check -contract runtime|store|http/auth|definition` judges instances of a contract as the server does, so
//! that tests in another language can hold their own judgement of the same instances against the server's. It reads one
//! JSON object per line, `{"name": …, "value": …}`, and answers each with a line of its own: `{"ok": true}`, or
//! `{"ok": false, "error": …}`.
//!
//! - `runtime` (the default) and `http/auth`: the name is a document of the contract, such as `runtimeControl` or
//!   `sessionRequest`.
//! - `store`: the name is a record kind and the value the body of a document. The body must be valid, and what the kind's
//!   type reads from it and writes again must be the same JSON: absent, null and empty kept apart, and the keys of every
//!   record object in their order. The answer holds what was written as `value`.
//! - `definition`: the name is a goal and the value the text of a factory definition. A valid one is answered with
//!   `{"definition", "body", "ignored", "adjusted"}` as `value`, a refused one with its problems.
//!
//! What is no contract, no such object or longer than [`LINE_MAX`] ends the command with exit status 2.

mod judges;
mod roundtrip;
#[cfg(test)]
mod roundtrip_tests;

use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;

use jsjson::{Object, Value};
use serde::Deserialize;
use serde_json::value::RawValue;

use judges::{Judge, Judgement};

const LINE_MAX: usize = 64 * 1024 * 1024;

/// A line. Its value stays the text it is, so the contract judges what was sent: a number no `f64` holds, or the escape of
/// a lone surrogate, which JavaScript writes and no Rust text can hold.
#[derive(Deserialize)]
struct Instance<'a> {
    name: String,
    #[serde(borrow)]
    value: &'a RawValue,
}

fn main() -> ExitCode {
    let arguments: Vec<String> =
        std::env::args_os().skip(1).map(|argument| argument.to_string_lossy().into_owned()).collect();
    if let Err(problem) = run(&arguments, io::stdin().lock(), io::stdout().lock()) {
        eprintln!("contract-check: {problem}");
        return ExitCode::from(2);
    }
    ExitCode::SUCCESS
}

fn run(arguments: &[String], mut input: impl BufRead, mut output: impl Write) -> Result<(), String> {
    let judge = judge(arguments)?;
    while let Some(line) = read_line(&mut input)? {
        let Instance { name, value } =
            serde_json::from_slice(&line).map_err(|error| format!("unreadable request: {error}"))?;
        let answer = Value::from(answer(judge(&name, value.get()))).to_json();
        writeln!(output, "{answer}").map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// The judge of the contract the arguments name.
fn judge(arguments: &[String]) -> Result<Judge, String> {
    let options: Vec<&str> = arguments.iter().flat_map(|argument| argument.splitn(2, '=')).collect();
    let contract = match options[..] {
        [] => "runtime",
        ["-contract" | "--contract", contract] => contract,
        _ => return Err("use -contract runtime, store, http/auth or definition".to_owned()),
    };
    judges::of(contract).ok_or_else(|| format!("unknown contract {contract}"))
}

/// The next line without its end; None after the last.
fn read_line(input: &mut impl BufRead) -> Result<Option<Vec<u8>>, String> {
    let mut line = Vec::new();
    input.take(LINE_MAX as u64 + 1).read_until(b'\n', &mut line).map_err(|error| error.to_string())?;
    if line.is_empty() {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    } else if line.len() > LINE_MAX {
        return Err(format!("a line is longer than {LINE_MAX} bytes"));
    }
    Ok(Some(line))
}

fn answer(judgement: Judgement) -> Object {
    let (error, value) = match judgement {
        Ok(value) => (None, value),
        Err(refused) => (Some(refused.error), refused.value),
    };
    Object::new().with("ok", error.is_none()).with("error", Value::or_undefined(error)).with("value", value)
}
