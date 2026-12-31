use std::io;
use std::time::Duration;

use bytes::Bytes;

use super::{Ambiguous, Body, Framing};
use crate::conn::Connection;
use crate::head::{HTTP_1_1, Version};
use crate::headers::Headers;

/// Relays the body at the start of `input`: how that ended, what was written and what follows the body.
async fn relay(input: impl AsRef<[u8]>, framing: Framing, chunked: bool) -> (io::Result<()>, Vec<u8>, Bytes) {
    let mut written = Vec::new();
    let mut connection = Connection::new((input.as_ref(), &mut written), Duration::from_secs(60));
    let result = Body::new(&mut connection.reader, framing).relay(&mut connection.writer, chunked).await;
    let rest = connection.reader.piece(u64::MAX).await.unwrap();
    (result, written, rest)
}

fn stated(lines: &[&'static str], version: Version) -> Result<Option<Framing>, Ambiguous> {
    let lines: Vec<_> = lines.iter().map(|line| Bytes::from_static(line.as_bytes())).collect();
    Framing::stated(&Headers::parse(&lines).unwrap(), version)
}

#[test]
fn a_body_is_framed_in_one_way_or_the_message_is_refused() {
    let http_1_0 = Version::parse(b"HTTP/1.0").unwrap();
    for (lines, framing) in [
        (&[][..], None),
        (&["Content-Length: 05"], Some(Framing::Length(5))),
        (&["Content-Length: 5", "content-length: 5 "], Some(Framing::Length(5))),
        (&["Content-Length: 9223372036854775807"], Some(Framing::Length(i64::MAX as u64))),
        (&["Transfer-Encoding: Chunked", "Content-Length: 5", "Trailer: X-T"], Some(Framing::Chunked)),
        // Not the header, so the message has no body.
        (&["Transfer-Encoding : chunked"], None),
    ] {
        assert_eq!(stated(lines, HTTP_1_1), Ok(framing), "{lines:?}");
    }
    for lines in [
        &["Content-Length: 5", "Content-Length: 05"][..],
        &["Content-Length:"],
        &["Content-Length: +5"],
        &["Content-Length: 5, 5"],
        &["Content-Length: 9223372036854775808"],
        &["Transfer-Encoding: chunked", "Content-Length: x"],
        &["Transfer-Encoding: chunked", "Transfer-Encoding: chunked"],
        &["Transfer-Encoding: gzip, chunked"],
        &["Transfer-Encoding:"],
        &["Transfer-Encoding: chunked", "Trailer: X-T, content-length"],
    ] {
        assert_eq!(stated(lines, HTTP_1_1), Err(Ambiguous), "{lines:?}");
    }
    assert_eq!(stated(&["Transfer-Encoding: gzip", "Content-Length: 5"], http_1_0), Ok(Some(Framing::Length(5))));
}

#[tokio::test]
async fn relays_a_body_up_to_its_end_and_leaves_what_follows() {
    let chunks = "3\r\nabc\r\n0A;ext=1 \r\ndefghijklm\r\n000\r\nX-T: 1\r\n folded\r\n\r\nnext";
    for (input, framing, body, rest) in [
        ("abcnext", Framing::Length(3), "abc", "next"),
        ("next", Framing::Length(0), "", "next"),
        ("abc", Framing::UntilClose, "abc", ""),
        (chunks, Framing::Chunked, "abcdefghijklm", "next"),
        ("0\r\n\r\nnext", Framing::Chunked, "", "next"),
    ] {
        let (result, written, left) = relay(input, framing, false).await;
        assert!(result.is_ok(), "{input:?}");
        assert_eq!((written.as_slice(), left), (body.as_bytes(), rest.into()), "{input:?}");
    }
    let (_, written, _) = relay("abcdefghijklmnopq", Framing::Length(17), true).await;
    assert_eq!(written, b"11\r\nabcdefghijklmnopq\r\n0\r\n\r\n");
    assert_eq!(relay("", Framing::UntilClose, true).await.1, b"0\r\n\r\n");
}

#[tokio::test]
async fn a_body_that_breaks_off_or_whose_chunks_cannot_be_read_is_never_ended() {
    for (input, framing) in [
        ("ab", Framing::Length(3)),
        ("", Framing::Chunked),
        ("2\r\nab", Framing::Chunked),
        ("2\r\nab\r\n", Framing::Chunked),
        ("2\r\nabc\r\n0\r\n\r\n", Framing::Chunked),
        ("2\nab\r\n0\r\n\r\n", Framing::Chunked),
        ("2\r\nab\n0\r\n\r\n", Framing::Chunked),
        ("2;\r\r\nab\r\n0\r\n\r\n", Framing::Chunked),
        (" 2\r\nab\r\n0\r\n\r\n", Framing::Chunked),
        ("+2\r\nab\r\n0\r\n\r\n", Framing::Chunked),
        ("0x2\r\nab\r\n0\r\n\r\n", Framing::Chunked),
        (";\r\nab\r\n0\r\n\r\n", Framing::Chunked),
        ("00000000000000002\r\nab\r\n0\r\n\r\n", Framing::Chunked),
        ("2\r\nab\r\n0\r\nX-T\r\n\r\n", Framing::Chunked),
        ("2\r\nab\r\n0\r\nX-T: 1\n\n", Framing::Chunked),
        ("2\r\nab\r\n0\r\n", Framing::Chunked),
    ] {
        let (result, written, _) = relay(input, framing, true).await;
        assert!(result.is_err(), "{input:?}");
        assert!(!written.ends_with(b"0\r\n\r\n"), "{input:?}");
    }
}

#[tokio::test]
async fn bounds_what_a_chunked_body_holds_besides_its_data() {
    let bytewise = "1\r\nx\r\n".repeat(50_000) + "0\r\n\r\n";
    assert_eq!(relay(&bytewise, Framing::Chunked, false).await.1.len(), 50_000);
    let extended = |length: usize, count: usize| {
        let chunk = format!("1;{}\r\nx\r\n", "e".repeat(length));
        chunk.repeat(count) + "0\r\n\r\n"
    };
    assert!(relay(extended(1000, 16), Framing::Chunked, false).await.0.is_ok());
    assert!(relay(extended(1000, 17), Framing::Chunked, false).await.0.is_err());
    assert!(relay(extended(4092, 1), Framing::Chunked, false).await.0.is_ok());
    assert!(relay(extended(4093, 1), Framing::Chunked, false).await.0.is_err());
    let trailer = |length: usize| format!("0\r\nX: {}\r\n\r\n", "t".repeat(length));
    assert!(relay(trailer(16 * 1024 - 7), Framing::Chunked, false).await.0.is_ok());
    assert!(relay(trailer(16 * 1024 - 6), Framing::Chunked, false).await.0.is_err());
}
