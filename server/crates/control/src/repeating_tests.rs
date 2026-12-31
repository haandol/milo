use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::{Instant, sleep};

use crate::repeating::Repeating;

#[tokio::test(start_paused = true)]
async fn its_runs_never_overlap_and_one_that_panics_is_made_again() {
    let first = Instant::now();
    let begun = Arc::new(Mutex::new(Vec::new()));
    let (ended, panics) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let work = {
        let (begun, ended) = (begun.clone(), ended.clone());
        move || {
            let (begun, ended) = (begun.clone(), ended.clone());
            async move {
                begun.lock().unwrap().push(first.elapsed().as_millis());
                sleep(Duration::from_millis(20)).await;
                let run = begun.lock().unwrap().len();
                assert!(run != 2, "the second run");
                ended.fetch_add(1, SeqCst);
            }
        }
    };
    let panicked = {
        let panics = panics.clone();
        move |_: &base::Error| {
            panics.fetch_add(1, SeqCst);
        }
    };
    let repeating = Repeating::start(|| Duration::from_millis(10), work, panicked);
    sleep(Duration::from_millis(105)).await;
    assert_eq!(*begun.lock().unwrap(), [10, 40, 70, 100]);
    assert_eq!((ended.load(SeqCst), panics.load(SeqCst)), (2, 1));
    // The end waits for the run in progress, and no other begins.
    repeating.stop().await;
    assert_eq!((first.elapsed().as_millis(), ended.load(SeqCst)), (120, 3));
    sleep(Duration::from_secs(1)).await;
    assert_eq!(begun.lock().unwrap().len(), 4);
}
