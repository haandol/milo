use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rt_process::watch::{Event, Watch};

const SECOND: Duration = Duration::from_secs(1);

/// A watch on a clock the test sets, in microseconds.
fn watch() -> (Watch, Arc<AtomicU64>) {
    let clock = Arc::new(AtomicU64::new(0));
    let now = clock.clone();
    (Watch::with_clock(move || Duration::from_micros(now.load(Ordering::Relaxed))), clock)
}

#[test]
fn quiet_time_counts_from_the_last_output_while_waiting_and_from_nothing_once_ended() {
    let (watch, clock) = watch();
    let at = |seconds: u64| clock.store(seconds * 1_000_000, Ordering::Relaxed);
    assert_eq!(watch.quiet(), None, "no process waits");
    let stops = Arc::new(Mutex::new(Vec::new()));
    let seen = stops.clone();
    let wait = watch.begin(move |_, minimum| seen.lock().unwrap().push(minimum));
    at(4);
    watch.output();
    at(9);
    assert_eq!(watch.quiet(), Some(5 * SECOND));
    // Quiet for less than the order's bound: the process keeps running.
    assert!(!watch.stall(6 * SECOND));
    assert!(stops.lock().unwrap().is_empty());
    at(10);
    assert!(watch.stall(6 * SECOND));
    assert_eq!(*stops.lock().unwrap(), [6 * SECOND]);
    wait.end();
    assert_eq!(watch.quiet(), None);
    assert!(!watch.stall(Duration::ZERO), "a stall stopped a process after its wait ended");
}

#[test]
fn only_the_current_process_ends_its_wait() {
    let (watch, clock) = watch();
    let first = watch.begin(|_, _| {});
    clock.store(1_000_000, Ordering::Relaxed);
    let _second = watch.begin(|_, _| {});
    first.end();
    clock.store(3_000_000, Ordering::Relaxed);
    assert_eq!(watch.quiet(), Some(2 * SECOND));
}

#[test]
fn a_stopped_process_can_end_its_wait_at_once() {
    let (watch, _) = watch();
    let _wait = watch.begin(|wait, _| wait.end());
    assert!(watch.stall(Duration::ZERO));
    assert_eq!(watch.quiet(), None);
}

#[test]
fn quiet_time_is_whole_milliseconds_and_never_negative() {
    let (watch, clock) = watch();
    clock.store(1_000, Ordering::Relaxed);
    let _wait = watch.begin(|_, _| {});
    clock.store(2_999, Ordering::Relaxed);
    assert_eq!(watch.quiet(), Some(Duration::from_millis(1)));
    clock.store(500, Ordering::Relaxed);
    assert_eq!(watch.quiet(), Some(Duration::ZERO));
}

#[tokio::test(start_paused = true)]
async fn output_reaches_a_mirror_at_most_once_a_second_with_the_last_output_of_that_second() {
    use Event::{Idle, Output, Waiting};
    let sent = Arc::new(Mutex::new(Vec::new()));
    let seen = sent.clone();
    let watch = Watch::reported(move |event| seen.lock().unwrap().push(event), SECOND);
    // The paused clock runs only while the test sleeps, and then every timer due by then has fired.
    let just_after = |seconds: u32| tokio::time::sleep(seconds * SECOND + Duration::from_millis(1));
    let wait = watch.begin(|_, _| {});
    for _ in 0..3 {
        watch.output();
    }
    assert_eq!(*sent.lock().unwrap(), [Waiting, Output]);
    just_after(1).await;
    assert_eq!(*sent.lock().unwrap(), [Waiting, Output, Output]);
    just_after(1).await;
    assert_eq!(sent.lock().unwrap().len(), 3, "an interval without output reported one");
    // An end drops output still held back, so the mirror never sees output after the wait ended.
    watch.output();
    watch.output();
    wait.end();
    just_after(2).await;
    assert_eq!(*sent.lock().unwrap(), [Waiting, Output, Output, Output, Idle]);
    // The next wait reports its first output at once, whatever the last one held back.
    let _wait = watch.begin(|_, _| {});
    watch.output();
    assert_eq!(sent.lock().unwrap()[5..], [Waiting, Output]);
}
