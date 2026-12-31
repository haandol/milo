use std::path::PathBuf;

use cruntime::{HookResult, HookResultHook, HookResultStatus, Nullable, RuntimeError, RuntimeObservationPhase};
use jsjson::{Value, from_value, parse};
use rt_process::watch::Event;
use rt_sandbox::sandbox;
use rt_task::{DiscardResult, InvalidMessage, Launch, Message, Order, Outcome, read_line};

use crate::{ready, work_result};

fn parsed(line: &str) -> Message {
    Message::parse(line.as_bytes())
        .unwrap_or_else(|error| panic!("{line}: {error}"))
        .unwrap_or_else(|| panic!("{line} is a message of Node's"))
}

#[test]
fn each_worker_message_reads_as_what_it_states() {
    let none = Outcome::default();
    let hook = HookResult {
        duration_ms: 3,
        output: "stopped".to_owned(),
        ..HookResult::new(HookResultHook::BeforeRemove, HookResultStatus::Passed)
    };
    for (line, message) in [
        (r#"{"type":"boot"}"#, Message::Boot),
        (r#"{"type":"started","at":0}"#, Message::Started { at: 0 }),
        (r#"{"at":1.7e12,"type":"started"}"#, Message::Started { at: 1_700_000_000_000 }),
        (r#"{"type":"phase","phase":"planning"}"#, Message::Phase { phase: RuntimeObservationPhase::Planning }),
        (r#"{"type":"model","event":"output"}"#, Message::Model { event: Event::Output }),
        (
            r#"{"type":"completed","outcome":{"result":null,"error":null,"terminated":false,"activeMs":0}}"#,
            Message::Completed { outcome: none },
        ),
        (
            r#"{"type":"discarded","discarded":false,"hook":null}"#,
            Message::Discarded(DiscardResult { discarded: false, hook: None }),
        ),
        (
            r#"{"type":"discarded","discarded":true,"hook":{"hook":"beforeRemove","status":"passed","durationMs":3,"output":"stopped"}}"#,
            Message::Discarded(DiscardResult { discarded: true, hook: Some(hook) }),
        ),
    ] {
        assert_eq!(parsed(line), message, "{line}");
    }

    let Message::Ready { readiness } = parsed(&format!(r#"{{"type":"ready","readiness":{}}}"#, ready())) else {
        panic!("no readiness")
    };
    assert!(readiness.runtime && !readiness.model_configured, "{readiness:?}");
    assert_eq!(readiness.codex.as_deref(), Some(cruntime::CODEX_VERSION));
    let absent = r#"{"runtime":false,"codex":null,"adrWriter":null,"ontologyWriter":null,"modelConfigured":false}"#;
    let probed = parsed(&format!(r#"{{"type":"probed","readiness":{absent}}}"#));
    assert_eq!(probed, Message::Probed { readiness: Default::default() });

    let line = format!(
        r#"{{"type":"completed","outcome":{{"result":{},"error":"cancelled","terminated":true,"activeMs":3}}}}"#,
        work_result("")
    );
    let Message::Completed { outcome } = parsed(&line) else { panic!("no outcome") };
    assert!(outcome.terminated && outcome.active_ms == 3, "{outcome:?}");
    assert_eq!(outcome.error, Some(RuntimeError::Cancelled));
    assert_eq!(outcome.result.unwrap().model.as_deref(), Some("fixture-model"));
}

/// The worker writes its messages as the same type the task reads.
#[test]
fn a_message_reads_as_what_was_written() {
    let completed = format!(
        r#"{{"type":"completed","outcome":{{"result":{},"error":null,"terminated":true,"activeMs":3}}}}"#,
        work_result(r#","interrupted":true"#)
    );
    let ready = format!(r#"{{"type":"ready","readiness":{}}}"#, ready());
    for line in [
        &completed,
        &ready,
        r#"{"type":"boot"}"#,
        r#"{"type":"started","at":5}"#,
        r#"{"type":"phase","phase":"checking"}"#,
        r#"{"type":"model","event":"idle"}"#,
        r#"{"type":"discarded","discarded":true,"hook":null}"#,
    ] {
        let message = parsed(line);
        assert_eq!(parsed(&jsjson::encode(&message).unwrap()), message, "{line}");
    }
}

#[test]
fn malformed_or_unexpected_worker_messages_are_refused() {
    let ready = ready();
    let more = ready.replacen('{', r#"{"key":"x","#, 1);
    let lines = [
        "",
        "null",
        "5",
        r#""boot""#,
        "[]",
        "{}",
        "not json",
        r#"{"type":"launch"}"#,
        r#"{"type":null}"#,
        r#"{"type":"boot","extra":1}"#,
        r#"{"extra":1}"#,
        r#"{"type":"boot"} {"type":"boot"}"#,
        r#"{"type":"ready"}"#,
        r#"{"type":"ready","readiness":null}"#,
        r#"{"type":"ready","readiness":{"runtime":true}}"#,
        &format!(r#"{{"type":"ready","readiness":{more}}}"#),
        &format!(r#"{{"type":"ready","readiness":{}}}"#, ready.replacen("true", "null", 1)),
        &format!(r#"{{"type":"ready","readiness":{}}}"#, ready.replacen("true", "1", 1)),
        &format!(r#"{{"type":"ready","readiness":{}}}"#, ready.replacen(r#""codex-cli"#, r#"5,"x":""#, 1)),
        &format!(r#"{{"type":"ready","readiness":{ready},"at":1}}"#),
        r#"{"type":"started","at":-1}"#,
        r#"{"type":"started","at":1.5}"#,
        r#"{"type":"started"}"#,
        r#"{"type":"started","at":"1"}"#,
        r#"{"type":"started","at":null}"#,
        r#"{"type":"started","at":9223372036854775807}"#,
        r#"{"type":"started","at":1e400}"#,
        r#"{"type":"phase","phase":"deploying"}"#,
        r#"{"type":"phase","phase":null}"#,
        r#"{"type":"model","event":"stalled"}"#,
        r#"{"type":"completed","outcome":null}"#,
        r#"{"type":"completed","outcome":{"result":null,"error":null,"terminated":true}}"#,
        r#"{"type":"completed","outcome":{"result":null,"error":null,"terminated":"true","activeMs":0}}"#,
        r#"{"type":"completed","outcome":{"result":null,"error":"leaked provider detail","terminated":true,"activeMs":0}}"#,
        r#"{"type":"completed","outcome":{"result":{"unknown":true},"error":null,"terminated":true,"activeMs":0}}"#,
        r#"{"type":"completed","outcome":{"result":null,"error":null,"terminated":true,"activeMs":0.5}}"#,
        r#"{"type":"completed","outcome":{"result":null,"error":null,"terminated":true,"activeMs":9007199254740992}}"#,
        r#"{"type":"discarded","discarded":true}"#,
        r#"{"type":"discarded","discarded":null,"hook":null}"#,
        r#"{"type":"discarded","discarded":true,"hook":{"hook":"beforeRemove"}}"#,
        r#"{"type":"boot","cmd":"NODE_"}"#,
        r#"{"cmd":"HANDLE"}"#,
    ];
    for line in lines {
        assert_eq!(Message::parse(line.as_bytes()), Err(InvalidMessage), "{line}");
    }
}

#[test]
fn a_message_of_nodes_own_channel_never_reaches_the_task() {
    assert_eq!(Message::parse(br#"{"cmd":"NODE_HANDLE_ACK"}"#), Ok(None));
    assert_eq!(Message::parse(br#"{"type":"boot","cmd":"NODE_HANDLE_ACK"}"#), Ok(None));
}

/// Every sandbox option goes through the channel: one the launch left out would silently fall back to a default in the
/// worker.
#[test]
fn the_worker_builds_the_sandbox_the_task_was_given() {
    // It names every field, so a new one is sent here too.
    let options = sandbox::Options {
        codex_executable: "/fixture/codex".to_owned(),
        bun_executable: Some("/fixture/bun".to_owned()),
        adr_writer_path: "/fixture/adr-writer".into(),
        ontology_writer_path: "/fixture/ontology-writer".into(),
        work_root: Some("/fixture/work".into()),
        runtime_read_roots: vec!["/fixture/a".to_owned(), "/fixture/b".to_owned()],
        bwrap_executable: Some("/fixture/bwrap".to_owned()),
        unshare_executable: Some("/fixture/unshare".to_owned()),
        mise_executable: Some("/fixture/mise".to_owned()),
        tools_root: Some("/fixture/tools".into()),
        model_catalog: Some("/fixture/catalog.json".into()),
    };
    let cache = PathBuf::from("/fixture/cache");
    let launch = |sandbox, workspace_cache, discard| {
        let launch = Launch { input: None, model: "fixture-model", sandbox, workspace_cache, discard };
        parse(jsjson::encode(&Order::Launch(launch)).unwrap()).unwrap()
    };
    let whole = launch(&options, Some(&cache), Nullable::Null);
    assert_eq!(from_value::<sandbox::Options>(whole.member("sandbox").clone()).unwrap(), options);
    assert_eq!(whole.member("workspaceCache"), &Value::from("/fixture/cache"));
    assert!(whole.member("discard").is_null());

    // A default is left out.
    let least = launch(&Default::default(), None, Nullable::Absent);
    let sent = parse(
        r#"{"type":"launch","input":null,"model":"fixture-model","sandbox":{"codexExecutable":"","adrWriterPath":"","ontologyWriterPath":""}}"#,
    );
    assert_eq!(least, sent.unwrap());
}

#[test]
fn the_other_orders_carry_what_the_worker_needs() {
    for (order, text) in [
        (
            Order::Run { base_url: "http://127.0.0.1:41234/v1" },
            r#"{"type":"run","baseUrl":"http://127.0.0.1:41234/v1"}"#,
        ),
        (Order::Cancel, r#"{"type":"cancel"}"#),
        (Order::Stall { quiet_ms: 60_000 }, r#"{"type":"stall","quietMs":60000}"#),
    ] {
        assert_eq!(parse(jsjson::encode(&order).unwrap()), parse(text), "{text}");
    }
}

#[tokio::test]
async fn a_line_past_its_limit_is_skipped_as_an_empty_one_and_a_partial_line_is_none() {
    let mut channel = tokio::io::BufReader::with_capacity(4, &b"12345678\n123456789\n\nnext\npartial"[..]);
    let mut lines = Vec::new();
    while let Some(line) = read_line(&mut channel, 8).await {
        lines.push(String::from_utf8(line).unwrap());
    }
    assert_eq!(lines, ["12345678", "", "", "next"]);
}
