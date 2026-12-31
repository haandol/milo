//! The test DynamoDB as one program reaches it, which shows what tables the program makes and deletes.

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt, copy};
use tokio::net::{TcpListener, TcpStream};

/// A way to the test DynamoDB of one program. It keeps what the program sends.
pub struct Database {
    pub url: String,
    sent: Arc<Mutex<Vec<u8>>>,
}

impl Database {
    pub async fn start() -> Database {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let sent = Arc::new(Mutex::new(Vec::new()));
        let kept = sent.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                tokio::spawn(forward(client, kept.clone()));
            }
        });
        Database { url, sent }
    }

    /// The table the program's last call of this operation names; None without such a call.
    pub fn table(&self, operation: &str) -> Option<String> {
        let sent = String::from_utf8_lossy(&self.sent.lock().unwrap()).into_owned();
        let (_, call) = sent.rsplit_once(&format!("DynamoDB_20120810.{operation}"))?;
        let (_, name) = call.split_once(r#""TableName":""#)?;
        Some(name.split_once('"')?.0.to_owned())
    }

    /// Whether the table is there.
    pub async fn has(&self, name: &str) -> bool {
        let client = table::local_client(&storetest::endpoint(), "us-east-1");
        client.describe_table().table_name(name).send().await.is_ok()
    }
}

/// Forwards one connection until either side ends it.
async fn forward(client: TcpStream, sent: Arc<Mutex<Vec<u8>>>) {
    let address = storetest::endpoint().parse::<http::Uri>().unwrap().authority().unwrap().to_string();
    let Ok(database) = TcpStream::connect(address).await else { return };
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_database, mut to_database) = database.into_split();
    let requests = async {
        let mut part = vec![0; 64 * 1024];
        while let Ok(length @ 1..) = from_client.read(&mut part).await {
            sent.lock().unwrap().extend_from_slice(&part[..length]);
            if to_database.write_all(&part[..length]).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = requests => {}
        _ = copy(&mut from_database, &mut to_client) => {}
    }
}
