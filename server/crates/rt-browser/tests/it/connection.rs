use std::time::Duration;

use ctx::Ctx;
use jsjson::obj;
use rt_browser::cdp::{Connection, EVENT_BUFFER, Failure};
use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex, sink};

use crate::pipes::{Answer, MESSAGE_BYTES, Pipes, answer, ended};
use crate::soon;

#[tokio::test(start_paused = true)]
async fn a_command_gets_the_reply_of_its_own_id_whatever_the_replies_order() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let first = pipes.call("", "Browser.first", Some(obj! { "n" => 1 }));
    let one = pipes.next().await;
    let second = pipes.call("S1", "Page.second", None);
    let two = pipes.next().await;

    assert_ne!(one.id, two.id);
    assert_eq!((&*one.method, &one.session_id), ("Browser.first", &None));
    assert_eq!(one.params, Some(obj! { "n" => 1 }));
    assert_eq!((&*two.method, two.session_id.as_deref()), ("Page.second", Some("S1")));

    pipes.reply(two.id, r#"{"v":"second"}"#).await;
    pipes.reply(one.id, r#"{"v":"first"}"#).await;
    assert_eq!(soon(first).await.unwrap(), Ok(answer("first")));
    assert_eq!(soon(second).await.unwrap(), Ok(answer("second")));
}

#[tokio::test(start_paused = true)]
async fn a_refusal_keeps_its_code_and_nothing_of_the_browsers_text() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let refused = pipes.call("S", "DOM.focus", None);
    let id = pipes.next().await.id;
    let refusal = r#"{"code":-32000,"message":"Element is not focusable"}"#;
    pipes.message(format!(r#"{{"id":{id},"error":{refusal},"sessionId":"S"}}"#)).await;
    let failure = soon(refused).await.unwrap().unwrap_err();
    assert_eq!(failure, Failure::Refused(-32000));
    assert!(!format!("{failure} {failure:?}").contains("focusable"));

    let refused = pipes.call("", "Browser.x", None);
    let id = pipes.next().await.id;
    pipes.message(format!(r#"{{"id":{id},"error":"not an object"}}"#)).await;
    assert!(matches!(soon(refused).await.unwrap(), Err(Failure::Refused(_))));
}

#[tokio::test(start_paused = true)]
async fn a_result_of_another_shape_is_malformed() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let call = pipes.call("", "Browser.x", None);
    let id = pipes.next().await.id;
    pipes.reply(id, r#"{"v":7}"#).await;
    assert_eq!(soon(call).await.unwrap(), Err(Failure::Malformed("Browser.x")));
}

#[tokio::test(start_paused = true)]
async fn a_text_with_half_a_character_is_read_with_a_replacement() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    // A page may cut an emoji in two; the browser writes such a half as an escape, and bytes that are not UTF-8 may come
    // from the application beside it.
    for (written, read) in [(&br#""a\ud83db""#[..], "a\u{fffd}b"), (b"\"a\xffb\"", "a\u{fffd}b")] {
        let call = pipes.call("", "Browser.x", None);
        let id = pipes.next().await.id;
        pipes.message([format!(r#"{{"id":{id},"result":{{"v":"#).as_bytes(), written, b"}}"].concat()).await;
        assert_eq!(soon(call).await.unwrap(), Ok(answer(read)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_ends_with_its_context_and_its_late_reply_is_ignored() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let past = Ctx::background().with_timeout(Duration::ZERO);
    let call = pipes.connection.call::<Answer>(&past, "", "Browser.x", None);
    assert_eq!(call.await, Err(Failure::Ended));

    let (ctx, guard) = Ctx::background().with_cancel();
    let slow = pipes.call_in(ctx, "", "Browser.slow", None);
    let late = pipes.next().await;
    assert_eq!(late.method, "Browser.slow", "a command of an ended context is not sent");
    guard.cancel();
    assert_eq!(soon(slow).await.unwrap(), Err(Failure::Ended));

    let next = pipes.call("", "Browser.next", None);
    let id = pipes.next().await.id;
    pipes.reply(late.id, r#"{"v":"late"}"#).await;
    pipes.reply(id, r#"{"v":"next"}"#).await;
    assert_eq!(soon(next).await.unwrap(), Ok(answer("next")));
}

#[tokio::test(start_paused = true)]
async fn a_browser_that_reads_nothing_holds_a_command_only_as_long_as_its_context() {
    let (commands, _unread) = duplex(16);
    let (_silent, replies) = duplex(16);
    let connection = Connection::open(commands, replies, MESSAGE_BYTES);
    for _ in 0..4 {
        let ctx = Ctx::background().with_timeout(Duration::from_secs(5));
        let call = connection.call::<Answer>(&ctx, "", "Browser.unread", None);
        assert_eq!(soon(call).await, Err(Failure::Ended));
    }
}

#[tokio::test(start_paused = true)]
async fn the_end_of_the_pipe_ends_the_connection_and_drops_an_unterminated_message() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let call = pipes.call("", "Browser.x", None);
    let id = pipes.next().await.id;
    pipes.replies.write_all(format!(r#"{{"id":{id},"result":{{}}}}"#).as_bytes()).await.unwrap();
    pipes.replies.shutdown().await.unwrap();
    assert_eq!(soon(call).await.unwrap(), Err(Failure::Closed));
    assert_eq!(soon(pipes.call("", "Browser.y", None)).await.unwrap(), Err(Failure::Closed));
    let background = Ctx::background();
    let waited = pipes.connection.wait(&background, "", "Page.loadEventFired", |_| true);
    assert_eq!(soon(waited).await.unwrap_err(), Failure::Closed);
}

#[tokio::test(start_paused = true)]
async fn a_message_over_the_bound_ends_the_connection() {
    // Within one read, and across many.
    for bound in [64, 100 * 1024] {
        // One byte too long, and one that never ends.
        for (over, end) in [(bound + 1, "\0"), (2 * bound, "")] {
            let mut pipes = Pipes::open(bound);
            let message = |id: i64, length: usize| {
                let (head, tail) = (format!(r#"{{"id":{id},"result":{{"v":""#), r#""}}"#);
                format!("{head}{}{tail}", "x".repeat(length - head.len() - tail.len()))
            };
            let full = pipes.call("", "Browser.full", None);
            let id = pipes.next().await.id;
            pipes.message(message(id, bound)).await;
            assert!(soon(full).await.unwrap().is_ok(), "a message of exactly the bound is delivered");

            let call = pipes.call("", "Browser.over", None);
            let id = pipes.next().await.id;
            // The connection stops reading once the message is over the bound, so the write may fail.
            let _ = soon(pipes.replies.write_all((message(id, over) + end).as_bytes())).await;
            assert_eq!(soon(call).await.unwrap(), Err(Failure::Oversized));
            assert_eq!(soon(pipes.call("", "Browser.after", None)).await.unwrap(), Err(Failure::Oversized));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn replies_to_no_command_and_what_is_not_json_are_ignored() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let call = pipes.call("", "Browser.x", None);
    let id = pipes.next().await.id;
    let junk = [
        "not json".to_owned(),
        String::new(),
        "[1,2,3]".to_owned(),
        "null".to_owned(),
        r#""text""#.to_owned(),
        r#"{"id":"#.to_owned(),
        format!(r#"{{"id":{},"result":{{"v":"wrong"}}}}"#, id + 1000),
        format!(r#"{{"id":"{id}","result":{{"v":"string id"}}}}"#),
        format!(r#"{{"id":{id}.5,"result":{{"v":"fraction id"}}}}"#),
        r#"{"method":"","params":{}}"#.to_owned(),
        r#"{"params":{"v":"no method"}}"#.to_owned(),
        // Nested deeper than any stack could follow.
        "[".repeat(100_000),
        format!(r#"{{"method":"E","params":{}{}}}"#, "[".repeat(100_000), "]".repeat(100_000)),
    ];
    for message in junk {
        pipes.message(message).await;
    }
    pipes.message(b"\xff\xfe").await;
    pipes.reply(id, r#"{"v":"right"}"#).await;
    assert_eq!(soon(call).await.unwrap(), Ok(answer("right")));
}

#[tokio::test(start_paused = true)]
async fn a_wait_takes_an_event_that_came_before_or_after_it_once() {
    const CREATED: &str = "Target.targetCreated";
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    pipes.event("", CREATED, r#"{"n":1}"#).await;
    pipes.event("", CREATED, r#"{"n":2}"#).await;
    pipes.settle().await;

    let connection = pipes.connection.clone();
    let background = Ctx::background();
    let second = connection.wait(&background, "", CREATED, |params| params.get() == r#"{"n":2}"#);
    assert_eq!(soon(second).await.unwrap().get(), r#"{"n":2}"#);
    let first = connection.wait(&background, "", CREATED, |_| true);
    assert_eq!(soon(first).await.unwrap().get(), r#"{"n":1}"#);

    let later = connection.wait(&background, "", CREATED, |_| true);
    let events = async {
        pipes.event("", "Target.targetDestroyed", r#"{"n":3}"#).await;
        pipes.event("", CREATED, r#"{"n":4}"#).await;
    };
    let (later, ()) = soon(async { tokio::join!(later, events) }).await;
    assert_eq!(later.unwrap().get(), r#"{"n":4}"#);
    assert_eq!(pipes.kept("", CREATED).await, None);
}

#[tokio::test(start_paused = true)]
async fn events_stay_in_their_session_and_only_named_sessions_keep_them() {
    const LIFECYCLE: &str = "Page.lifecycleEvent";
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let connection = pipes.connection.clone();
    let attached = tokio::spawn(async move { connection.attach(&Ctx::background(), "T1").await });
    let id = pipes.next().await.id;
    pipes.reply(id, r#"{"sessionId":"S1"}"#).await;
    // The new session's first event comes right after the reply, before the caller can name the session.
    pipes.event("S1", LIFECYCLE, r#"{"name":"init"}"#).await;
    pipes.event("S2", LIFECYCLE, r#"{"name":"other session"}"#).await;
    pipes.event("", LIFECYCLE, r#"{"name":"browser"}"#).await;
    assert_eq!(soon(attached).await.unwrap(), Ok("S1".to_owned()));
    pipes.settle().await;

    assert_eq!(pipes.kept("S1", LIFECYCLE).await.as_deref(), Some(r#"{"name":"init"}"#));
    assert_eq!(pipes.kept("S1", LIFECYCLE).await, None, "another session's event");
    assert_eq!(pipes.kept("S2", LIFECYCLE).await, None, "an event of a session nobody named");

    // S2 is named now, so its events are kept from here on.
    pipes.event("S2", LIFECYCLE, r#"{"name":"named"}"#).await;
    pipes.settle().await;
    assert_eq!(pipes.kept("S2", LIFECYCLE).await.as_deref(), Some(r#"{"name":"named"}"#));
    assert_eq!(pipes.kept("", LIFECYCLE).await.as_deref(), Some(r#"{"name":"browser"}"#));
}

#[tokio::test(start_paused = true)]
async fn a_session_keeps_only_its_newest_events() {
    const DATA: &str = "Network.dataReceived";
    let extra = 10;
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    for n in 0..EVENT_BUFFER + extra {
        pipes.event("", DATA, &format!(r#"{{"n":{n}}}"#)).await;
    }
    pipes.settle().await;
    let newest: Vec<_> = (extra..EVENT_BUFFER + extra).map(|n| format!(r#"{{"n":{n}}}"#)).collect();
    assert_eq!(pipes.all_kept("", DATA).await, newest);

    // Two of these events fit in the bound together, three do not.
    let mut small = Pipes::open(1024);
    let params = |n: usize| format!(r#"{{"n":{n},"pad":"{}"}}"#, "p".repeat(400));
    for n in 0..5 {
        small.event("", DATA, &params(n)).await;
    }
    small.settle().await;
    assert_eq!(small.all_kept("", DATA).await, [params(3), params(4)]);
}

#[tokio::test(start_paused = true)]
async fn draining_and_forgetting_drop_kept_events() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    // Naming the session tracks it.
    assert_eq!(pipes.kept("S", "Page.x").await, None);
    pipes.event("S", "Page.lifecycleEvent", r#"{"name":"load"}"#).await;
    pipes.event("S", "Page.frameNavigated", r#"{"n":1}"#).await;
    pipes.settle().await;
    pipes.connection.drain("S", "Page.lifecycleEvent");
    assert_eq!(pipes.kept("S", "Page.lifecycleEvent").await, None);
    assert_eq!(pipes.all_kept("S", "Page.frameNavigated").await, [r#"{"n":1}"#], "another method's events stay");

    pipes.event("S", "Page.frameNavigated", r#"{"n":2}"#).await;
    pipes.settle().await;
    pipes.connection.forget("S");
    pipes.event("S", "Page.frameNavigated", r#"{"n":3}"#).await;
    pipes.settle().await;
    assert_eq!(pipes.kept("S", "Page.frameNavigated").await, None);
}

#[tokio::test(start_paused = true)]
async fn closing_ends_the_commands_and_closes_both_pipes() {
    let mut pipes = Pipes::open(MESSAGE_BYTES);
    let call = pipes.call("", "Browser.x", None);
    pipes.next().await;
    pipes.connection.close();
    assert_eq!(soon(call).await.unwrap(), Err(Failure::Closed));
    assert_eq!(soon(pipes.call("", "Browser.y", None)).await.unwrap(), Err(Failure::Closed));
    assert_eq!(soon(pipes.commands.read_u8()).await.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    let refused = async { while pipes.replies.write_all(b"{}\0").await.is_ok() {} };
    soon(refused).await;
    pipes.connection.close();
}

#[tokio::test(start_paused = true)]
async fn dropping_the_connection_closes_both_pipes() {
    let (commands, mut theirs) = duplex(64);
    let (mut replies, ours) = duplex(64);
    drop(Connection::open(commands, ours, MESSAGE_BYTES));
    assert_eq!(soon(theirs.read(&mut [0])).await.unwrap(), 0);
    soon(async { while replies.write_all(b"{}\0").await.is_ok() {} }).await;
}

#[tokio::test(start_paused = true)]
async fn no_bytes_of_the_browser_break_the_connection() {
    let seeds: [&[u8]; 9] = [
        b"{\"id\":1,\"result\":{\"v\":\"1\"}}\0",
        b"{\"id\":1,\"error\":{\"code\":-1,\"message\":\"m\"}}\0",
        b"{\"id\":2,\"result\":{\"sessionId\":\"S\"}}\0{\"method\":\"E\",\"params\":{},\"sessionId\":\"S\"}\0",
        b"{\"method\":\"E\",\"params\":{\"a\":[1,2]}}\0{\"method\":\"E\"}\0",
        b"{\"id\":1,\"result\":{\"v\":3}}\0",
        b"\0\0garbage\0{\0",
        &[b'y'; 300],
        b"{\"id\":1,\"result\":",
        b"\xff\0",
    ];
    let mut random = fastrand::Rng::with_seed(1);
    for round in 0..5000 {
        let mut bytes = seeds[round % seeds.len()].to_vec();
        // The first rounds are the seeds as they are.
        for _ in 0..if round < seeds.len() { 0 } else { random.usize(1..8) } {
            let at = random.usize(0..=bytes.len());
            match random.u8(0..4) {
                0 => bytes.insert(at, random.u8(..)),
                1 => bytes.truncate(at),
                2 => bytes.splice(at..at, seeds[random.usize(..seeds.len())].iter().copied()).for_each(drop),
                _ => bytes.iter_mut().skip(at).take(1).for_each(|byte| *byte = random.u8(..)),
            }
        }
        let (mut replies, ours) = duplex(1024);
        let connection = Connection::open(sink(), ours, 256);
        let background = Ctx::background();
        let browser = async {
            let _ = replies.write_all(&bytes).await;
            drop(replies);
        };
        // The end of the replies ends every command and wait.
        let work = async {
            tokio::join!(
                connection.call::<Answer>(&background, "", "M", obj! { "n" => 1 }),
                connection.attach(&background, "T"),
                connection.wait(&background, "", "E", |params| params.get().len() > 2),
                browser,
            )
        };
        let _ = soon(work).await;
        let closed = connection.call::<Answer>(&background, "", "M", None).await;
        assert!(closed.unwrap_err().is_disconnected());
        assert!(connection.wait(&ended(), "", "none", |_| true).await.unwrap_err().is_disconnected());
    }
}
