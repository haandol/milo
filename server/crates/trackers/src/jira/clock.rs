//! JQL's date-times: Jira reads one as wall-clock time in its user's zone, to the minute.

use std::sync::PoisonError;
use std::time::Duration;

use base::Result;
use domain::Code;
use tokio::time::Instant;
use tz::Zone;

use super::Jira;
use crate::api::Api;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;

/// How long a user's time zone is used before Jira is asked again.
const ZONE_AGE: Duration = Duration::from_secs(10 * 60);

/// The zone's wall-clock time at an instant, as `YYYY-MM-DD HH:mm`.
fn wall_clock(at: i64, zone: &Zone) -> String {
    js::iso_string(zone.local(at) as f64)[..16].replacen('T', " ", 1)
}

/// The JQL date-time that names no instant later than `at` for a user of the zone. Before the zone sets its clocks back,
/// the wall-clock time recurs and may be read as its later instant, so within three hours of that the time three hours
/// earlier is written.
pub fn at_or_before(at: f64, zone: &Zone) -> String {
    let at = at as i64;
    let is_repeated = zone.offset(at + 3 * HOUR) < zone.offset(at);
    wall_clock(if is_repeated { at - 3 * HOUR } else { at }, zone)
}

/// The JQL date-time that names no instant earlier than `at` for a user of the zone: the wall-clock minute at or after it.
/// Just after the zone set its clocks back, the wall-clock time occurred before and may be read as its earlier instant, so
/// within three hours of that the time three hours later is written.
pub fn at_or_after(at: f64, zone: &Zone) -> String {
    let at = at as i64;
    let is_repeated = zone.offset(at - 3 * HOUR) > zone.offset(at);
    wall_clock(if is_repeated { at + 3 * HOUR } else { at } + MINUTE - 1, zone)
}

impl Jira {
    /// The time zone the connection's user reads JQL in. An answer without a known zone is `provider_unavailable`, as no
    /// time could be written for it.
    pub(super) async fn zone(&self, api: &Api<'_>) -> Result<Zone> {
        let key = format!("{} {}", api.connection.origin, api.connection.id);
        let known = self.zones.lock().unwrap_or_else(PoisonError::into_inner).get(&key).cloned();
        if let Some((zone, _)) = known.filter(|(_, read_at)| read_at.elapsed() < ZONE_AGE) {
            return Ok(zone);
        }
        let user = api.read("/rest/api/3/myself").await?;
        let zone = tz::load(&user.text("timeZone")).map_err(|_| Code::ProviderUnavailable)?;
        self.zones.lock().unwrap_or_else(PoisonError::into_inner).set(key, (zone.clone(), Instant::now()));
        Ok(zone)
    }
}
