use std::io::ErrorKind;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{Instant, sleep};

use super::Connection;

const IDLE: Duration = Duration::from_secs(60);

#[tokio::test(start_paused = true)]
async fn is_idle_once_neither_direction_moved_data_for_the_timeout() {
    let (stream, mut far) = tokio::io::duplex(64);
    let mut connection = Connection::new(tokio::io::split(stream), IDLE);
    let started = Instant::now();
    let traffic = async {
        sleep(Duration::from_secs(50)).await;
        far.write_all(b"in").await.unwrap();
        sleep(Duration::from_secs(50)).await;
        let mut sent = [0; 3];
        far.read_exact(&mut sent).await.unwrap();
        far
    };
    let reads = async {
        assert_eq!(connection.reader.piece(9).await.unwrap(), "in");
        connection.reader.piece(9).await.unwrap_err().kind()
    };
    let writes = async {
        sleep(Duration::from_secs(100)).await;
        connection.writer.write(&b"out"[..]).await.unwrap();
    };
    let (_far, ended, ()) = tokio::join!(traffic, reads, writes);
    // The read that waits fails when the time after the last write is over, not after the last read.
    assert_eq!((ended, started.elapsed()), (ErrorKind::TimedOut, Duration::from_secs(160)));
    connection.activity.idle().await;
    assert_eq!(started.elapsed(), Duration::from_secs(160));
}

#[tokio::test]
async fn takes_lines_and_pieces_within_their_limits() {
    let mut reader = Connection::new((&b"one\r\ntwo\nthree\nfour"[..], tokio::io::sink()), IDLE).reader;
    assert_eq!(reader.line(5).await.unwrap(), "one\r\n");
    assert_eq!(reader.line(3).await.unwrap_err().kind(), ErrorKind::InvalidData);
    assert_eq!(reader.line(4).await.unwrap(), "two\n");
    assert_eq!(reader.piece(2).await.unwrap(), "th");
    assert_eq!(reader.line(100).await.unwrap(), "ree\n");
    assert_eq!(reader.line(4).await.unwrap_err().kind(), ErrorKind::InvalidData);
    assert_eq!(reader.line(100).await.unwrap_err().kind(), ErrorKind::UnexpectedEof);
    assert_eq!(reader.piece(100).await.unwrap(), "four");
    assert_eq!(reader.piece(100).await.unwrap(), "");
    assert!(!reader.ready().await.unwrap());
}
