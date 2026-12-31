use std::io::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jsjson::Object;
use logging::Log;
use rules::telemetry::AlarmMetrics;

/// The JSON lines that the code under test wrote: its log's, or the metrics of the installation's alarms.
#[derive(Clone, Default)]
pub struct Lines(Arc<Mutex<Vec<u8>>>);

impl Lines {
    pub fn new() -> Lines {
        Lines::default()
    }

    /// A log that writes here what a function's log writes.
    pub fn log(&self) -> Log {
        Log::new(self.clone(), |_| None)
    }

    /// Alarm metrics that are written here: `Dependencies { alarm_metrics: lines.alarm_metrics(), ..all }`.
    pub fn alarm_metrics(&self) -> AlarmMetrics {
        let lines = self.clone();
        AlarmMetrics::to("milo", move |line| {
            lines.written().extend([line.as_bytes(), b"\n"].concat());
        })
    }

    fn written(&self) -> MutexGuard<'_, Vec<u8>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lines since the last time they were taken.
    pub fn take(&self) -> Vec<Object> {
        let written = std::mem::take(&mut *self.written());
        let lines = written.split(|byte| *byte == b'\n').filter(|line| !line.is_empty());
        lines.map(|line| jsjson::decode(line).expect("a line of JSON")).collect()
    }
}

impl Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.written().extend(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
