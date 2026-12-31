//! Appends how it was started to a file beside the link it was started by, prints what the test left there, and exits
//! with 0. See `rt_testkit::launch_recorder`.

use std::fs::{self, OpenOptions};
use std::io::{Write, stdout};
use std::path::Path;

use rt_testkit::launch_recorder::{ANSWER, Launch, RECORDS};

fn main() {
    // This comes first, before anything here opens a descriptor of its own; reading a link opens none.
    let target = |number| fs::read_link(format!("/proc/self/fd/{number}")).ok();
    let descriptors =
        (3..4096).filter_map(|number| Some((number, target(number)?.to_string_lossy().into_owned()))).collect();
    let mut args = std::env::args();
    let link = args.next().expect("a launcher is started by a path");
    let launch = Launch { args: args.collect(), env: std::env::vars().collect(), descriptors };
    let record = jsjson::encode(&launch).expect("a launch is written as JSON") + "\n";

    let directory = Path::new(&link).parent().expect("the link is in a directory");
    let mut records =
        OpenOptions::new().append(true).create(true).open(directory.join(RECORDS)).expect("a new record");
    records.write_all(record.as_bytes()).expect("the record is written");
    if let Ok(answer) = fs::read(directory.join(ANSWER)) {
        stdout().write_all(&answer).expect("the answer is printed");
    }
}
