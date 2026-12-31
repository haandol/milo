use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Request, Response, Uri};
use httpc::testing::Server;
use httpc::{Body, Client, HttpClient, Proxies};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn proxies(variables: &[(&str, &str)]) -> Proxies {
    Proxies::read(|name| variables.iter().find(|(key, _)| *key == name).map(|(_, value)| value.to_string()))
}

fn is_proxied(variables: &[(&str, &str)], target: &str) -> bool {
    proxies(variables).of(&target.parse::<Uri>().unwrap()).is_some()
}

#[test]
fn chooses_the_proxy_by_the_scheme_of_the_request() {
    let https = [("HTTPS_PROXY", "proxy:3128")];
    assert!(is_proxied(&https, "https://h/") && !is_proxied(&https, "http://h/"));
    let http = [("HTTPS_PROXY", ""), ("http_proxy", "http://proxy")];
    assert!(is_proxied(&http, "http://h/") && !is_proxied(&http, "https://h/"));
    assert!(!is_proxied(&[("ALL_PROXY", "proxy")], "https://h/"));
    assert!(!is_proxied(&[("HTTPS_PROXY", "http://%")], "https://h/"));
}

#[test]
fn reaches_the_machine_itself_without_a_proxy() {
    let all = [("HTTP_PROXY", "proxy"), ("HTTPS_PROXY", "proxy")];
    for target in ["http://localhost:8080/", "https://127.0.0.1/", "http://127.8.9.1/", "http://[::1]/"] {
        assert!(!is_proxied(&all, target), "{target}");
    }
}

#[test]
fn leaves_out_the_hosts_no_proxy_names() {
    let excepted = |list: &str, target: &str| !is_proxied(&[("HTTPS_PROXY", "proxy"), ("NO_PROXY", list)], target);
    for (list, target) in [
        ("*", "https://h/"),
        ("a, Example.com", "https://EXAMPLE.com/"),
        ("example.com", "https://a.b.example.com/"),
        (".example.com", "https://a.example.com/"),
        ("*.example.com", "https://a.example.com/"),
        ("example.com:443", "https://example.com/"),
        ("10.0.0.0/8", "https://10.200.1.1:8443/"),
        ("10.1.2.3", "https://10.1.2.3/"),
        ("10.1.2.3:8443", "https://10.1.2.3:8443/"),
        ("2001:db8::/32", "https://[2001:db8:1::1]/"),
        ("[2001:db8::1]:443", "https://[2001:db8::1]/"),
        ("0.0.0.0/0", "https://1.2.3.4/"),
    ] {
        assert!(excepted(list, target), "{list} {target}");
    }
    for (list, target) in [
        ("", "https://h/"),
        ("example.com", "https://notexample.com/"),
        (".example.com", "https://example.com/"),
        ("*.example.com", "https://example.com/"),
        ("example.com:80", "https://example.com/"),
        ("10.0.0.0/8", "https://11.0.0.1/"),
        ("10.0.0.0/33", "https://10.0.0.1/"),
        ("10.1.2.3:80", "https://10.1.2.3/"),
        ("2001:db8::/32", "https://[2001:db9::1]/"),
    ] {
        assert!(!excepted(list, target), "{list} {target}");
    }
}

#[tokio::test]
async fn sends_a_plain_request_to_the_proxy_itself() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let proxy = {
        let seen = seen.clone();
        Server::start(move |request: Request<Bytes>| {
            let authorization = request.headers()["proxy-authorization"].to_str().unwrap().to_owned();
            seen.lock().unwrap().push((request.uri().to_string(), authorization));
            async { Ok(Response::new(Body::from("forwarded"))) }
        })
        .await
    };
    let address = proxy.url().replace("http://", "http://us%40er:pass@");
    let client = HttpClient::with_proxies(proxies(&[("HTTP_PROXY", &address)]), false);
    let request = Request::get("http://example.invalid/a?b").body(Bytes::new()).unwrap();
    let answer = client.send(request).await.unwrap();
    assert_eq!(answer.into_body().read_all(100).await.unwrap(), "forwarded");
    let expected = ("http://example.invalid/a?b".to_owned(), "Basic dXNAZXI6cGFzcw==".to_owned());
    assert_eq!(*seen.lock().unwrap(), [expected]);
}

/// Answers the first connection with `answer` and says what it was sent.
async fn proxied(answer: &'static [u8], scheme: &str) -> (Vec<u8>, httpc::Error) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("{scheme}://user:pass@{}", listener.local_addr().unwrap());
    let accepted = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut sent = vec![0; 1024];
        let read = stream.read(&mut sent).await.unwrap();
        stream.write_all(answer).await.unwrap();
        sent.truncate(read);
        sent
    });
    let client = HttpClient::with_proxies(proxies(&[("https_proxy", &address)]), false);
    let request = Request::post("https://example.invalid/secret").body("body".into()).unwrap();
    let error = client.send(request).await.unwrap_err();
    (accepted.await.unwrap(), error)
}

#[tokio::test]
async fn asks_a_proxy_for_a_tunnel_to_an_https_server() {
    let (sent, error) = proxied(b"HTTP/1.1 502 Bad Gateway\r\n\r\n", "http").await;
    let sent = String::from_utf8(sent).unwrap();
    assert!(sent.starts_with("CONNECT example.invalid:443 HTTP/1.1\r\n"), "{sent}");
    assert!(sent.contains("Proxy-Authorization: Basic dXNlcjpwYXNz\r\n"), "{sent}");
    assert!(!sent.contains("secret") && !error.may_have_arrived());
}

#[tokio::test]
async fn speaks_socks_to_a_socks_proxy() {
    // Version 5 and one method, a user name with a password, which this proxy does not accept.
    let (sent, error) = proxied(&[5, 0xFF], "socks5").await;
    assert_eq!(sent, [5, 1, 2]);
    assert!(!error.may_have_arrived());
}
