//! What the task orders, as the worker reads it.

use std::time::Duration;

use jsjson::{Object, Value};

/// One order of the task's. It is read leniently: the task is the worker's own parent, so what is no order is ignored.
#[derive(Debug, PartialEq)]
pub(crate) enum Order {
    /// Starts the worker's operation. Its members are read by [`crate::launch::Launch::read`].
    Launch(Object),
    /// Hands the work its model gateway.
    Run { base_url: String },
    /// Stops the work.
    Cancel,
    /// Stops the waiting model process as stalled if it stayed that quiet.
    Stall { quiet: Duration },
}

impl Order {
    /// Reads one line of the channel; None when it is no order.
    pub fn read(line: &[u8]) -> Option<Order> {
        let Ok(Value::Object(message)) = jsjson::parse_bytes(line) else { return None };
        // Node's own messages on a channel never reach its program.
        let command = message.string("cmd").and_then(|command| command.strip_prefix("NODE_"));
        if command.is_some_and(|command| !command.is_empty()) {
            return None;
        }
        match message.string("type")?.to_str()? {
            "launch" => Some(Order::Launch(message)),
            "run" => Some(Order::Run { base_url: message.string("baseUrl")?.well_formed().into_owned() }),
            "cancel" => Some(Order::Cancel),
            "stall" => Some(Order::Stall { quiet: milliseconds(message.number("quietMs")?) }),
            _ => None,
        }
    }
}

/// Milliseconds as a duration, within what one holds.
fn milliseconds(ms: f64) -> Duration {
    Duration::try_from_secs_f64(ms.max(0.0) / 1000.0).unwrap_or(Duration::MAX)
}

/// Whether the URL is the loopback model gateway's: plain HTTP to 127.0.0.1 without credentials, at the `/v1` route.
/// Spellings that only a URL parser's normalization would make one are refused.
pub(crate) fn is_loopback_gateway(base_url: &str) -> bool {
    let Ok(url) = uri::parse(base_url) else { return false };
    url.scheme() == "http"
        && url.opaque().is_empty()
        && !url.host().starts_with('[')
        && url.hostname() == "127.0.0.1"
        && url.user().is_none_or(uri::UserInfo::is_empty)
        && (url.port().is_empty() || url.port().parse::<u16>().is_ok())
        && url.escaped_path() == "/v1"
}
