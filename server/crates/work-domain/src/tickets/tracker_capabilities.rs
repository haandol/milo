use workscope::ticket::TrackerCapabilities;

/// Whether the connections of a tracker with these capabilities are polled: only when its events are taken in as work
/// and it can be polled. A tracker nothing serves has the default capabilities, none at all, and is not.
pub fn polled_tracker(capabilities: TrackerCapabilities) -> bool {
    capabilities.intake && capabilities.poll
}

/// Whether a CloudWatch alarm name prefix can match an alarm of the installation itself, every one of which is named
/// `<namespace>-…`: the prefix begins with that, or is a beginning of it.
pub fn own_alarm_prefix(namespace: &str, prefix: &str) -> bool {
    let own = format!("{namespace}-");
    own.starts_with(prefix) || prefix.starts_with(&own)
}
