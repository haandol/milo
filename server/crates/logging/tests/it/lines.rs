use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use logging::Log;

/// What was logged, for a test that reads it.
#[derive(Clone, Default)]
struct Written(Arc<Mutex<Vec<u8>>>);

impl Write for Written {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Written {
    fn text(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

fn log(level: Option<&str>) -> (Log, Written) {
    let written = Written::default();
    let level = level.map(str::to_owned);
    let log = Log::new(written.clone(), |name| level.clone().filter(|_| name == "AWS_LAMBDA_LOG_LEVEL"));
    (log, written)
}

#[test]
fn a_line_is_written_when_the_level_of_the_function_admits_it() {
    for (level, expected) in [
        (Some("TRACE"), "DEBUG debug,INFO info,WARN warn,ERROR error"),
        (Some("debug"), "DEBUG debug,INFO info,WARN warn,ERROR error"),
        (Some("INFO"), "INFO info,WARN warn,ERROR error"),
        (Some(" Warn "), "WARN warn,ERROR error"),
        (Some("ERROR"), "ERROR error"),
        (Some("FATAL"), ""),
        (Some("WARNING"), "INFO info,WARN warn,ERROR error"),
        (Some(""), "INFO info,WARN warn,ERROR error"),
        (None, "INFO info,WARN warn,ERROR error"),
    ] {
        let (log, written) = log(level);
        log.debug("debug", &[]);
        log.info("info", &[]);
        log.warn("warn", &[]);
        log.error("error", &[]);
        let lines = written.text();
        let lines: Vec<String> = lines
            .lines()
            .map(|line| jsjson::parse(line).unwrap())
            .map(|line| {
                let line = line.as_object().unwrap();
                format!("{} {}", line.text("level"), line.text("msg"))
            })
            .collect();
        assert_eq!(lines.join(","), expected, "{level:?}");
    }
}

#[test]
fn a_line_is_one_json_object_with_its_fields_in_order() {
    let (log, written) = log(None);
    log.error("a \"line\"\\", &[("entry", "<a&b>\u{e9}\u{7f}"), ("code", "\n\r\t\u{8}\u{1f}\u{2028}\u{2029}")]);
    let line = written.text();
    let (time, rest) = line.strip_prefix("{\"time\":\"").unwrap().split_once('"').unwrap();
    assert!(time.starts_with("20") && time.as_bytes()[10] == b'T' && time.ends_with('Z'), "{time}");
    let expected = r#","level":"ERROR","msg":"a \"line\"\\","entry":"<a&b>"#.to_owned()
        + "\u{e9}\u{7f}"
        + r#"","code":"\n\r\t\u0008\u001f\u2028\u2029"}"#
        + "\n";
    assert_eq!(rest, expected);
}

#[test]
fn lines_of_several_threads_do_not_mix() {
    let (log, written) = log(None);
    std::thread::scope(|scope| {
        for thread in ["a", "b", "c", "d"] {
            let log = log.clone();
            scope.spawn(move || (0..100).for_each(|_| log.info("line", &[("thread", &thread.repeat(100))])));
        }
    });
    let text = written.text();
    assert_eq!(text.lines().count(), 400);
    assert!(text.lines().all(|line| jsjson::parse(line).is_ok()));
}
