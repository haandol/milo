use std::sync::LazyLock;

use regex::Regex;

static OFFSET: LazyLock<Regex> =
    LazyLock::new(|| js::ascii_pattern(r"^[+\-\x{2212}](?:[01][0-9]|2[0-3])(?::?[0-5][0-9])?$"));

/// Whether a pattern schedule may name the zone, as `Intl.DateTimeFormat` judges it: a zone name ICU takes, in any ASCII
/// letter case, or a UTC offset of hours and minutes such as `+09:00`, `-0530` or `+09`.
pub(crate) fn is_time_zone(zone: &str) -> bool {
    OFFSET.is_match(zone) || tz::valid(zone)
}
