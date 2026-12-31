use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use crate::{Fixture, Message, NAME, TestNetwork, answer, assert_closed, listen, origin, public};

const PUBLIC_ONLY: &[&[&str]] = &[&["93.184.216.34"]];

#[tokio::test]
async fn forwards_an_absolute_uri_request_to_a_public_name_keeping_its_host() {
    let fixture = Fixture::new(TestNetwork::new().await);
    let answer = fixture.get("http://registry.example.test/pkg?version=1").await;
    assert_eq!(
        (answer.status(), answer.body.as_str()),
        (200, "registry-ok GET /pkg?version=1 registry.example.test")
    );
    assert_eq!(fixture.network.connected(), [public(80)]);
}

#[tokio::test]
async fn refuses_an_absolute_uri_request_to_a_destination_that_is_not_public() {
    let fixture = Fixture::new(TestNetwork::new().await.name("metadata.example.test", &[&["169.254.169.254"]]));
    for uri in [
        "http://169.254.169.254/latest/meta-data/iam/security-credentials/",
        "http://169.254.170.2/v2/credentials",
        "http://127.0.0.1:1/v1/responses",
        "http://[::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://metadata.example.test/",
        "http://unknown.example.test/",
    ] {
        assert_eq!(fixture.get(uri).await.status(), 403, "{uri}");
    }
    assert_eq!(fixture.network.connected(), []);
}

#[tokio::test]
async fn refuses_requests_it_cannot_vet_or_would_have_to_originate() {
    let fixture = Fixture::new(TestNetwork::new().await);
    for uri in [
        "https://registry.example.test/",
        "http://user:secret@registry.example.test/",
        "http://user@registry.example.test/",
        "http://registry.example.test:0/",
        "http://registry.example.test:65536/",
        "http://registry.example.test#fragment",
        "http:registry.example.test/",
        "http:///pkg",
        "/pkg",
        "//registry.example.test/pkg",
        "registry.example.test:80",
        "*",
        "http://registry.example.test/a\tb",
        "http://registry.example.test/a b",
        "http://registry.example.test/%zz",
    ] {
        assert_eq!(fixture.get(uri).await.status(), 400, "{uri}");
    }
    assert_eq!(fixture.tunnel("registry.example.test").await.0, 400);
    assert_eq!(fixture.network.connected(), []);
    assert_eq!(fixture.network.resolved(), [""; 0]);
}

#[tokio::test]
async fn uses_only_the_public_answer_and_resolves_once_for_each_request_against_rebinding() {
    // A rebinding resolver answers with a public address first and with loopback afterwards; the proxy never asks twice.
    let network = TestNetwork::new()
        .await
        .name("mixed.example.test", &[&["10.0.0.5", "2606:4700:4700::1111", "93.184.216.34"]])
        .name("rebind.example.test", &[&["93.184.216.34"], &["127.0.0.1"]]);
    let fixture = Fixture::new(network);
    assert_eq!(fixture.tunnel("mixed.example.test:443").await.0, 200);
    assert_eq!(fixture.get("http://rebind.example.test/one").await.status(), 200);
    assert_eq!(fixture.network.resolved(), ["mixed.example.test", "rebind.example.test"]);
    // The next request resolves again, sees the loopback answer and is refused without dialling it.
    assert_eq!(fixture.get("http://rebind.example.test/two").await.status(), 403);
    assert_eq!(fixture.network.connected(), [public(443), public(80)]);
}

/// The filtering a workspace hook sees: a public registry is reached, while the metadata and credential endpoints and a
/// name with only private answers are refused, and only the public address is dialled.
#[tokio::test]
async fn refuses_the_fetches_of_a_hook_to_metadata_credentials_and_private_names() {
    let fixture = Fixture::new(TestNetwork::new().await.name("internal.example.test", &[&["10.0.0.8"]]));
    let registry = fixture.get("http://registry.example.test/pkg").await;
    assert_eq!(registry.status(), 200);
    assert!(registry.body.starts_with("registry-ok "));
    for uri in [
        "http://169.254.169.254/latest/meta-data/",
        "http://169.254.170.2/v2/credentials",
        "http://internal.example.test/",
    ] {
        assert_eq!(fixture.get(uri).await.status(), 403, "{uri}");
    }
    assert_eq!(fixture.network.connected(), [public(80)]);
}

#[tokio::test]
async fn refuses_protocol_upgrades_and_other_demands_it_does_not_meet() {
    let fixture = Fixture::new(TestNetwork::new().await);
    let long = "x".repeat(16 * 1024);
    let refused = async |status: u16, version: &str, headers: &str| {
        let request = format!("GET http://registry.example.test/ HTTP/{version}\r\n{headers}\r\n");
        assert_eq!(fixture.send(&request).await.status(), status, "{version} {headers:.80}");
    };
    refused(501, "1.1", "Host: a\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n").await;
    refused(501, "1.1", "Host: a\r\nConnection: keep-alive, upgrade\r\nUpgrade: h2c\r\n").await;
    refused(417, "1.1", "Host: a\r\nExpect: payment\r\n").await;
    refused(400, "1.1", "").await;
    refused(400, "1.1", "Host: a\r\nHost: a\r\n").await;
    refused(400, "1", "Host: a\r\n").await;
    refused(400, "1.1", "Host: a\r\nno colon\r\n").await;
    refused(400, "1.1", &format!("Host: a\r\nX: {long}\r\n")).await;
    refused(400, "1.1", "Host: a\r\nContent-Length: 1\r\nContent-Length: 2\r\n").await;
    refused(400, "1.1", "Host: a\r\nTransfer-Encoding: gzip, chunked\r\n").await;
    assert_eq!(
        fixture.send("\r\nGET http://registry.example.test/ HTTP/1.1\r\nHost: a\r\n\r\n").await.status(),
        400
    );
    assert_eq!(fixture.network.connected(), []);
    // HTTP/1.0 needs no Host header, and none of its headers is forwarded as one.
    let request = "GET http://registry.example.test/ HTTP/1.0\r\n\r\n";
    let answered = fixture.send(request).await;
    assert_eq!((answered.status(), answered.header("Connection")), (200, Some("close")));
}

#[tokio::test]
async fn answers_bad_gateway_when_the_vetted_address_cannot_be_reached() {
    let fixture = Fixture::new(TestNetwork::default().name(NAME, PUBLIC_ONLY));
    assert_eq!(fixture.tunnel("registry.example.test:443").await.0, 502);
    assert_eq!(fixture.get("http://registry.example.test/").await.status(), 502);
    assert_eq!(fixture.network.connected(), [public(443), public(80)]);
}

#[tokio::test]
async fn answers_bad_gateway_when_the_answer_cannot_be_read() {
    for unreadable in [
        "",
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\n",
        "SSH-2.0-server\r\n",
        "HTTP/1.1 20 OK\r\n\r\n",
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: h2c\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 1\r\nContent-Length: 2\r\n\r\nab",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\nab",
        "HTTP/1.1 200 OK\r\nno colon\r\n\r\n",
    ] {
        let port = origin(move |_| unreadable.to_owned()).await;
        let fixture = Fixture::new(TestNetwork::default().name(NAME, PUBLIC_ONLY).server(80, port));
        assert_eq!(fixture.get("http://registry.example.test/").await.status(), 502, "{unreadable:?}");
    }
}

/// A client library reads a numeric URL host as IPv4, so the proxy vets the address it denotes.
#[tokio::test]
async fn reads_numeric_url_hosts_as_the_ipv4_address_they_denote() {
    let fixture = Fixture::new(TestNetwork::new().await);
    for uri in ["http://2130706433/", "http://0x7f.1/", "http://0177.0.0.1/", "http://169.254.43518/"] {
        assert_eq!(fixture.get(uri).await.status(), 403, "{uri}");
    }
    assert_eq!(fixture.get("http://1.2.3.999999999999/").await.status(), 400);
    assert_eq!(fixture.network.connected(), []);
    // 1572395042 is the public address in decimal; the origin sees the normalized host.
    let answer = fixture.get("http://1572395042/a/./b/../c").await;
    assert_eq!((answer.status(), answer.body.as_str()), (200, "registry-ok GET /a/c 93.184.216.34"));
    assert_eq!(fixture.network.connected(), [public(80)]);
}

#[tokio::test]
async fn relays_request_bodies_and_streamed_answers_on_a_connection_that_is_kept_alive() {
    let reporting = |request: Message| {
        let connection = request.header("Connection").unwrap_or("none").to_owned();
        answer(&format!("{} {connection} {}", request.line, request.body))
    };
    // An answer without a length is delimited by the end of its connection.
    let streaming = |_| "HTTP/1.1 200 OK\r\nConnection: close\r\nX-Kept: yes\r\n\r\nstreamed body".to_owned();
    let network = TestNetwork::default().name(NAME, PUBLIC_ONLY);
    let fixture = Fixture::new(network.server(80, origin(reporting).await).server(8080, origin(streaming).await));
    let mut client = fixture.connect().await;
    let mut send = async |request: &str| {
        client.write_all(request.as_bytes()).await.unwrap();
        Message::read(&mut client, false).await
    };

    let upload = "POST http://registry.example.test/upload HTTP/1.1\r\nHost: registry.example.test\r\n";
    let answered = send(&format!("{upload}Content-Length: 5\r\n\r\nhello")).await;
    // The proxy asks the destination to close its connection and keeps the client's open.
    assert_eq!((answered.status(), answered.body.as_str()), (200, "POST /upload HTTP/1.1 close hello"));
    assert_eq!(answered.header("Connection"), Some("keep-alive"));
    assert_eq!(answered.header("Keep-Alive"), Some("timeout=5"));
    assert!(answered.header("Date").is_some_and(|date| date.ends_with(" GMT")));

    // The chunks, their extensions and the trailer are the client's; the body is forwarded in chunks of the proxy's.
    let chunks =
        "Transfer-Encoding: Chunked\r\n\r\n3\r\nhel\r\n2;name=value\r\nlo\r\n0\r\nX-Trailer: dropped\r\n\r\n";
    let answered = send(&format!("{upload}{chunks}")).await;
    assert_eq!((answered.status(), answered.body.as_str()), (200, "POST /upload HTTP/1.1 close hello"));

    let streamed =
        send("GET http://registry.example.test:8080/stream HTTP/1.1\r\nHost: registry.example.test:8080\r\n\r\n")
            .await;
    assert_eq!((streamed.status(), streamed.body.as_str()), (200, "streamed body"));
    assert_eq!(streamed.header("X-Kept"), Some("yes"));
    // A body without a length is relayed in chunks on the connection that stays open.
    assert_eq!(streamed.header("Transfer-Encoding"), Some("chunked"));
    assert_eq!(streamed.header("Connection"), Some("keep-alive"));

    // An answer to HEAD keeps the length of the body it does not have.
    let head =
        send("HEAD http://registry.example.test:8080/ HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n").await;
    assert_eq!((head.status(), head.header("Connection")), (200, Some("close")));
    assert_eq!(head.header("Transfer-Encoding"), None);
    assert_closed(&mut client).await;
}

#[tokio::test]
async fn forwards_the_headers_of_a_message_without_those_of_its_connection() {
    let report = |request: Message| {
        let headers: Vec<_> = request.headers.iter().map(|(name, value)| format!("{name}: {value}")).collect();
        let body = format!("{}\n{}", request.line, headers.join("\n"));
        let connection =
            "Connection: close, X-Hop\r\nX-Hop: 1\r\nKeep-Alive: timeout=9\r\nProxy-Authenticate: Basic\r\n";
        let kept = "x-twice: 1\r\nX-Twice: 2\r\nDate: Thu, 01 Jan 1970 00:00:00 GMT\r\n";
        format!("HTTP/1.1 299 Custom\r\n{connection}{kept}Content-Length: {}\r\n\r\n{body}", body.len())
    };
    let network = TestNetwork::default().name(NAME, PUBLIC_ONLY).server(8080, origin(report).await);
    let fixture = Fixture::new(network);
    let request = "GET http://Registry.Example.Test:08080/%2E%2e/a?b#c HTTP/1.1\r\n\
                   host: elsewhere.example\r\n\
                   accept: text/plain,\r\n \t text/html \r\n\
                   X-Listed: 1\r\n\
                   spaced name: 1\r\n\
                   CONNECTION: keep-alive, x-listed\r\n\
                   Keep-Alive: timeout=9\r\n\
                   Proxy-Authorization: Basic c2VjcmV0\r\n\
                   Proxy-Connection: keep-alive\r\n\
                   TE: trailers\r\n\
                   Trailer: X\r\n\
                   Upgrade: h2c\r\n\
                   pragma: no-cache\r\n\
                   Content-Length: 0\r\n\r\n";
    let answered = fixture.send(request).await;
    let forwarded = "GET /a?b HTTP/1.1\n\
                     Host: registry.example.test:8080\n\
                     Accept: text/plain, text/html\n\
                     Cache-Control: no-cache\n\
                     Pragma: no-cache\n\
                     Content-Length: 0\n\
                     Connection: close";
    assert_eq!(answered.body, forwarded);
    assert_eq!(answered.line, "HTTP/1.1 299 unknown");
    let length = forwarded.len().to_string();
    let headers = [
        ("Connection", "keep-alive"),
        ("Content-Length", &length),
        ("Date", "Thu, 01 Jan 1970 00:00:00 GMT"),
        ("Keep-Alive", "timeout=5"),
        ("X-Twice", "1"),
        ("X-Twice", "2"),
    ];
    assert_eq!(answered.headers, headers.map(|(name, value)| (name.to_owned(), value.to_owned())));
}

#[tokio::test]
async fn relays_an_answer_that_comes_before_the_body_and_ends_the_connection_behind_it() {
    let early = listen(|mut stream| async move {
        let mut head = [0; 16];
        stream.read_exact(&mut head).await.unwrap();
        let _ = stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 413 Too Large\r\nContent-Length: 3\r\n\r\nbig")
            .await;
        // The body never comes, and the connection stays open until the proxy ends it.
        let _ = stream.read_to_end(&mut Vec::new()).await;
    });
    let fixture = Fixture::new(TestNetwork::default().name(NAME, PUBLIC_ONLY).server(80, early.await));
    let mut client = fixture.connect().await;
    let head = "POST http://registry.example.test/ HTTP/1.1\r\nHost: a\r\nExpect: 100-Continue\r\nContent-Length: 9\r\n\r\n";
    client.write_all(head.as_bytes()).await.unwrap();
    assert_eq!(Message::read(&mut client, false).await.line, "HTTP/1.1 100 Continue");
    let answered = Message::read(&mut client, false).await;
    assert_eq!((answered.status(), answered.body.as_str()), (413, "big"));
    assert_closed(&mut client).await;
}

#[tokio::test]
async fn ends_the_connection_when_an_answer_breaks_off() {
    for (cut, relayed) in [
        ("HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\npart", "part"),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\npart", "4\r\npart\r\n"),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\npartial\r\n0\r\n\r\n", "4\r\npart\r\n"),
        ("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n-4\r\npart\r\n0\r\n\r\n", ""),
    ] {
        let port = origin(move |_| cut.to_owned()).await;
        let fixture = Fixture::new(TestNetwork::default().name(NAME, PUBLIC_ONLY).server(80, port));
        let mut client = fixture.connect().await;
        client.write_all(b"GET http://registry.example.test/ HTTP/1.1\r\nHost: a\r\n\r\n").await.unwrap();
        while client.fill_buf().await.unwrap() != b"" {
            let mut line = String::new();
            client.read_line(&mut line).await.unwrap();
            if line == "\r\n" {
                break;
            }
        }
        let mut body = String::new();
        client.read_to_string(&mut body).await.unwrap();
        assert_eq!(body, relayed, "{cut:?}");
    }
}

#[tokio::test]
async fn an_answer_until_the_end_of_its_connection_ends_the_one_of_an_older_client() {
    let port = origin(|_| "HTTP/1.0 200 OK\r\n\r\nstreamed".to_owned()).await;
    let fixture = Fixture::new(TestNetwork::default().name(NAME, PUBLIC_ONLY).server(80, port));
    let answered =
        fixture.send("GET http://registry.example.test/ HTTP/1.0\r\nConnection: keep-alive\r\n\r\n").await;
    assert_eq!((answered.header("Transfer-Encoding"), answered.header("Connection")), (None, Some("close")));
    assert_eq!(answered.body, "streamed");
}

#[tokio::test]
async fn relays_a_large_body_both_ways_at_once() {
    // The echo answers while it reads, so neither side may wait for the other to finish.
    let echo = listen(|stream| async move {
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        while line != "\r\n" {
            line.clear();
            stream.read_line(&mut line).await.unwrap();
        }
        stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
        let (mut reader, mut writer) = tokio::io::split(stream);
        let _ = tokio::io::copy(&mut (&mut reader).take(BODY as u64), &mut writer).await;
    });
    const BODY: usize = 8 * 1024 * 1024;
    let fixture = Fixture::new(TestNetwork::default().name(NAME, PUBLIC_ONLY).server(80, echo.await));
    let client = fixture.connect().await;
    let (reader, mut writer) = tokio::io::split(client);
    let head = format!("POST http://registry.example.test/ HTTP/1.1\r\nHost: a\r\nContent-Length: {BODY}\r\n\r\n");
    let sending = async {
        writer.write_all(head.as_bytes()).await.unwrap();
        writer.write_all(&vec![b'x'; BODY]).await.unwrap();
    };
    let mut reader = BufReader::new(reader);
    let ((), answered) = tokio::join!(sending, Message::read(&mut reader, false));
    assert_eq!(answered.body.len(), BODY);
}

/// A URL host is read as a WHATWG URL parser reads it: percent-decoded, mapped and converted to its ASCII form, so the
/// proxy vets and resolves the name a client library would look up. A host the conversion rejects, or raw non-ASCII in
/// the request line, is a bad request.
#[tokio::test]
async fn reads_internationalized_url_hosts_as_the_ascii_name_they_denote() {
    for (uri, status, name) in [
        ("http://b%C3%BCcher.example/", 200, Some("xn--bcher-kva.example")),
        ("http://B%C3%9CCHER.example/", 200, Some("xn--bcher-kva.example")),
        ("http://fa%C3%9F.de/", 200, Some("xn--fa-hia.de")),
        ("http://%F0%9F%98%80.example/", 200, Some("xn--e28h.example")),
        ("http://%EF%BC%A1.example/", 200, Some("a.example")),
        ("http://a%E3%80%82example/", 200, Some("a.example")),
        ("http://xn--bcher-kva.example/", 200, Some("xn--bcher-kva.example")),
        ("http://a%E2%80%8Db.example/", 400, None),
        ("http://%D8%A7%D9%84a.example/", 400, None),
        ("http://a%20b.example/", 400, None),
        ("http://B\u{fc}cher.example/", 400, None),
        ("http://%E2%80%8B.example/", 403, None),
        ("http://%EF%BC%91%EF%BC%92%EF%BC%97.0.0.1/", 403, None),
    ] {
        let mut network = TestNetwork::new().await;
        if let Some(name) = name {
            network = network.name(name, PUBLIC_ONLY);
        }
        let fixture = Fixture::new(network);
        assert_eq!(fixture.get(uri).await.status(), status, "{uri}");
        assert_eq!(fixture.network.resolved(), Vec::from_iter(name), "{uri}");
    }
}
