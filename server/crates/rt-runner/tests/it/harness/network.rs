//! The network behind the hooks' egress proxy, in which every address leads to one server of the test.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rt_egress::Network;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// The address of `registry.example.test`, the one public name.
pub const PUBLIC: IpAddr = IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34));

/// The names a hook may ask for, and the addresses that were dialled.
pub struct Names {
    origin: SocketAddr,
    dialled: Mutex<Vec<IpAddr>>,
}

impl Names {
    /// A network whose server answers every request with `registry-ok`.
    pub async fn new() -> Arc<Names> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") && client.read_buf(&mut head).await.unwrap() > 0 {}
                let answer = "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nregistry-ok";
                client.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        Arc::new(Names { origin, dialled: Mutex::default() })
    }

    pub fn dialled(&self) -> Vec<IpAddr> {
        self.dialled.lock().unwrap().clone()
    }
}

#[async_trait]
impl Network for Names {
    async fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        Ok(match host {
            "registry.example.test" => vec![PUBLIC],
            "internal.example.test" => vec![Ipv4Addr::new(10, 0, 0, 8).into()],
            _ => Vec::new(),
        })
    }

    async fn connect(&self, address: SocketAddr) -> io::Result<TcpStream> {
        self.dialled.lock().unwrap().push(address.ip());
        TcpStream::connect(self.origin).await
    }
}

/// A shell command that requests a URL, prints the answer's status and writes it with the body to a file.
pub fn fetch(url: &str, file: &str) -> String {
    format!(
        r#"bun -e 'require("http").get("{url}",r=>{{let b="";r.on("data",c=>b+=c);r.on("end",()=>{{require("fs").writeFileSync("{file}",r.statusCode+" "+b);console.log(r.statusCode)}})}})'"#
    )
}

/// Requests of the metadata service, the task's credentials and a private address, one after the other.
pub fn fetch_refused() -> String {
    [
        fetch("http://169.254.169.254/latest/meta-data/", "metadata.txt"),
        fetch("http://169.254.170.2/v2/credentials", "credentials.txt"),
        fetch("http://internal.example.test/", "internal.txt"),
    ]
    .join(" && ")
}
