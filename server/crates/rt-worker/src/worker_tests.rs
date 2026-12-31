use std::sync::Arc;
use std::time::Duration;

use ctx::Ctx;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::channel::{Outbox, write};
use crate::worker::Worker;

#[tokio::test]
async fn a_model_process_reports_its_quiet_time_and_a_stall_order_stops_the_waiting_one() {
    let (task, channel) = UnixStream::pair().unwrap();
    let (_read, transmit) = channel.into_split();
    let (outbox, queued) = Outbox::new();
    tokio::spawn(write(transmit, queued));
    let worker = Arc::new(Worker::new(&Ctx::background(), outbox));
    let mut reported = BufReader::new(task).lines();

    let (stop, mut stopped) = mpsc::unbounded_channel();
    let wait = worker.watch.begin(move |_, minimum| stop.send(minimum).unwrap());
    assert_eq!(reported.next_line().await.unwrap().unwrap(), r#"{"type":"model","event":"waiting"}"#);
    for order in [
        r#"{"type":"stall","quietMs":"0"}"#,
        r#"{"type":"stall"}"#,
        // The process stayed quiet for less than the order's time: it keeps running.
        r#"{"type":"stall","quietMs":60000}"#,
    ] {
        assert!(worker.follow(order.as_bytes()).is_none());
        assert!(stopped.try_recv().is_err(), "{order} stopped the process");
    }
    worker.follow(br#"{"type":"stall","quietMs":0}"#);
    assert_eq!(stopped.try_recv(), Ok(Duration::ZERO));
    wait.end();
    assert_eq!(reported.next_line().await.unwrap().unwrap(), r#"{"type":"model","event":"idle"}"#);
}
