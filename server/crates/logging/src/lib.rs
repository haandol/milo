//! The JSON lines the server logs: a time, a level, a message and named texts. Lambda drops the lines of a function by
//! their `level`, and metric filters and the operator's queries read the other fields, so the names are a contract.
//!
//! A line says what happened by a fixed name. What a provider answered, a credential or a person's text is no part of it.

use std::fmt::Write as _;
use std::io::Write;
use std::sync::{Arc, Mutex, PoisonError};

use jiff::Timestamp;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    /// The level Lambda's filter knows.
    fn name(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// Writes the lines, each whole, from any thread. Clones write to the same place.
#[derive(Clone)]
pub struct Log {
    /// The lowest level that is written; None writes nothing.
    least: Option<Level>,
    out: Arc<Mutex<dyn Write + Send>>,
}

impl Log {
    /// Writes to `out` what `AWS_LAMBDA_LOG_LEVEL` admits: `TRACE`, `DEBUG`, `INFO`, `WARN`, `ERROR` or `FATAL`, in any case. A
    /// line that Lambda would drop is not written at all. `FATAL` admits nothing, and any other value is `INFO`.
    pub fn new(out: impl Write + Send + 'static, lookup: impl Fn(&str) -> Option<String>) -> Log {
        let level = lookup("AWS_LAMBDA_LOG_LEVEL").unwrap_or_default().trim().to_ascii_uppercase();
        let least = match level.as_str() {
            "TRACE" | "DEBUG" => Some(Level::Debug),
            "WARN" => Some(Level::Warn),
            "ERROR" => Some(Level::Error),
            "FATAL" => None,
            _ => Some(Level::Info),
        };
        Log { least, out: Arc::new(Mutex::new(out)) }
    }

    pub fn debug(&self, message: &str, fields: &[(&str, &str)]) {
        self.write(Level::Debug, message, fields);
    }

    pub fn info(&self, message: &str, fields: &[(&str, &str)]) {
        self.write(Level::Info, message, fields);
    }

    pub fn warn(&self, message: &str, fields: &[(&str, &str)]) {
        self.write(Level::Warn, message, fields);
    }

    pub fn error(&self, message: &str, fields: &[(&str, &str)]) {
        self.write(Level::Error, message, fields);
    }

    /// A line that cannot be written is lost: nothing the server does depends on it.
    fn write(&self, level: Level, message: &str, fields: &[(&str, &str)]) {
        if self.least.is_none_or(|least| level < least) {
            return;
        }
        #[expect(clippy::disallowed_methods, reason = "the time of a log line")]
        let mut line = format!(r#"{{"time":"{}","level":"{}","msg":"#, Timestamp::now(), level.name());
        quote(&mut line, message);
        for (name, text) in fields {
            line.push(',');
            quote(&mut line, name);
            line.push(':');
            quote(&mut line, text);
        }
        line.push_str("}\n");
        let mut out = self.out.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = out.write_all(line.as_bytes());
    }
}

/// Appends `text` as a JSON string.
fn quote(line: &mut String, text: &str) {
    line.push('"');
    for character in text.chars() {
        match character {
            '"' => line.push_str("\\\""),
            '\\' => line.push_str("\\\\"),
            '\n' => line.push_str("\\n"),
            '\r' => line.push_str("\\r"),
            '\t' => line.push_str("\\t"),
            // The last two are line ends to some readers of lines.
            '\0'..'\u{20}' | '\u{2028}' | '\u{2029}' => {
                let _ = write!(line, "\\u{:04x}", character as u32);
            }
            _ => line.push(character),
        }
    }
    line.push('"');
}

/// Makes a panic state only where it happened. Its message can quote what the code was working on, such as a request or
/// a credential, and is printed even when the panic is caught. A command calls this before anything else.
pub fn hide_panic_messages() {
    std::panic::set_hook(Box::new(|panic| {
        let place = panic.location().map(ToString::to_string).unwrap_or_default();
        eprintln!("panicked at {place}");
    }));
}
