use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::{Fixture, Message, NAME, TestNetwork, assert_closed, listen, public};

#[tokio::test]
async fn tunnels_to_a_public_name_through_the_address_it_resolved() {
    let fixture = Fixture::new(TestNetwork::new().await);
    let (status, mut client) = fixture.tunnel("registry.example.test:443").await;
    assert_eq!(status, 200);
    client.write_all(b"ping").await.unwrap();
    let mut echoed = [0; 4];
    client.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"ping");
    assert_eq!(fixture.network.resolved(), [NAME]);
    // The network receives the vetted address, never the name, so a later resolution cannot redirect it.
    assert_eq!(fixture.network.connected(), [public(443)]);
}

#[tokio::test]
async fn relays_what_came_behind_the_request_head_first_and_the_answer_after_the_client_finished() {
    // A server that answers only after it read everything.
    let summing = listen(|mut stream| async move {
        let mut received = String::new();
        stream.read_to_string(&mut received).await.unwrap();
        stream.write_all(format!("received {received}").as_bytes()).await.unwrap();
    });
    let fixture = Fixture::new(TestNetwork::default().name(NAME, &[&["93.184.216.34"]]).server(443, summing.await));
    let mut client = fixture.connect().await;
    client.write_all(b"CONNECT registry.example.test:443 HTTP/1.0\r\n\r\nfirst").await.unwrap();
    assert_eq!(Message::read(&mut client, false).await.line, "HTTP/1.1 200 Connection Established");
    client.write_all(b" second").await.unwrap();
    client.shutdown().await.unwrap();
    let mut received = String::new();
    client.read_to_string(&mut received).await.unwrap();
    assert_eq!(received, "received first second");
}

#[tokio::test]
async fn refuses_a_tunnel_to_a_destination_that_is_not_public_without_dialling_it() {
    let network = TestNetwork::new()
        .await
        .name("localhost", &[&["127.0.0.1", "::1"]])
        .name("metadata.example.test", &[&["169.254.169.254"]])
        .name("loopback.example.test", &[&["127.0.0.1"]])
        .name("private.example.test", &[&["10.1.2.3", "192.168.0.10"]])
        .name("mapped.example.test", &[&["::ffff:10.0.0.1"]]);
    let fixture = Fixture::new(network);
    for target in [
        "127.0.0.1:443",
        "localhost:443",
        "[::1]:443",
        "169.254.169.254:80",
        "169.254.170.2:80",
        "10.0.0.1:443",
        "172.16.0.1:443",
        "192.168.0.1:443",
        "100.64.0.1:443",
        "[fe80::1]:443",
        "[fc00::1]:443",
        "[::ffff:10.0.0.1]:443",
        "[::ffff:127.0.0.1]:443",
        "metadata.example.test:80",
        "loopback.example.test:443",
        "private.example.test:443",
        "mapped.example.test:443",
        "2130706433:443",
        "0x7f000001:443",
        "127.1:443",
        "unknown.example.test:443",
    ] {
        let (status, mut client) = fixture.tunnel(target).await;
        assert_eq!(status, 403, "{target}");
        assert_closed(&mut client).await;
    }
    assert_eq!(fixture.network.connected(), []);
}

#[tokio::test]
async fn refuses_a_tunnel_request_it_cannot_read() {
    let fixture = Fixture::new(TestNetwork::new().await);
    for request in [
        "CONNECT registry.example.test HTTP/1.1\r\n\r\n",
        "CONNECT registry.example.test: HTTP/1.1\r\n\r\n",
        "CONNECT registry.example.test:0 HTTP/1.1\r\n\r\n",
        "CONNECT registry.example.test:65536 HTTP/1.1\r\n\r\n",
        "CONNECT registry.example.test:000443 HTTP/1.1\r\n\r\n",
        "CONNECT registry.example.test:+443 HTTP/1.1\r\n\r\n",
        "CONNECT :443 HTTP/1.1\r\n\r\n",
        "CONNECT []:443 HTTP/1.1\r\n\r\n",
        "CONNECT [registry.example.test]:443 HTTP/1.1\r\n\r\n",
        "CONNECT 2606:4700::1111:443 HTTP/1.1\r\n\r\n",
        "CONNECT user@registry.example.test:443 HTTP/1.1\r\n\r\n",
        "CONNECT http://registry.example.test:443 HTTP/1.1\r\n\r\n",
        "CONNECT b\u{fc}cher.example.test:443 HTTP/1.1\r\n\r\n",
        "CONNECT  registry.example.test:443 HTTP/1.1\r\n\r\n",
        "CONNECT registry.example.test:443 HTTP/2.0\r\n\r\n",
        "CONNECT registry.example.test:443\r\n\r\n",
        "CONNECT registry.example.test:443 HTTP/1.1\r\nno header\r\n\r\n",
        "connect registry.example.test:443 HTTP/1.1\r\nHost: registry.example.test\r\n\r\n",
    ] {
        assert_eq!(fixture.send(request).await.status(), 400, "{request:?}");
    }
    assert_eq!(fixture.network.connected(), []);
    assert_eq!(fixture.network.resolved(), [""; 0]);
}
