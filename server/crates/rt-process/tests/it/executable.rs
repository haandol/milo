use std::sync::mpsc;
use std::time::Duration;

use base::err;
use rt_process::{run_executable, spawn_apart};
use tokio::task::spawn_blocking;
use tokio::time::sleep;

#[test]
fn an_executable_ends_with_its_work_although_a_thread_still_waits() {
    let (_answer, never) = mpsc::channel::<()>();
    let (waits, waiting) = mpsc::channel();
    let ended = run_executable(async move {
        // As the lookup of a name does whose caller gave up.
        spawn_blocking(move || {
            waits.send(()).unwrap();
            never.recv()
        });
        waiting.recv().unwrap();
        Ok(7)
    });
    assert_eq!(ended.unwrap(), 7);
    assert_eq!(run_executable::<()>(async { Err(err!("no channel")) }).unwrap_err().to_string(), "no channel");
}

#[test]
fn a_timer_ends_while_work_that_a_timer_woke_holds_its_thread() {
    let heard = run_executable(async {
        let (hears, heard) = mpsc::channel();
        let work = spawn_apart(async move {
            sleep(Duration::from_millis(10)).await;
            // As a long check of a workspace holds it: until the other timer was heard, or for as long as nobody hears it.
            heard.recv_timeout(Duration::from_secs(10)).is_ok()
        });
        tokio::spawn(async move {
            sleep(Duration::from_millis(100)).await;
            hears.send(())
        });
        Ok(work.await?)
    });
    assert!(heard.unwrap(), "no thread waited for the timer");
}
