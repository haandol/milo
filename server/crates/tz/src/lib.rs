//! Reads time zones from one database wherever the server runs: the IANA database the `jiff-tzdb` crate embeds, at
//! the version `Cargo.lock` pins, never the host's zone files. The same code would otherwise answer differently on a
//! developer machine, in Lambda and in the runtime image, so every zone the server uses comes from [`load`]. The
//! names it takes are the ones JavaScript's Intl (ICU) takes, in any ASCII letter case, each read as the zone ICU
//! reads for it (`data/zones.json`, which `testdata/generate.ts` writes).

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use jiff::Timestamp;
use jiff::tz::TimeZone;

/// A time zone.
#[derive(Clone, PartialEq)]
pub struct Zone(Arc<TimeZone>);

/// A name [`load`] does not take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnknownZone(pub String);

impl fmt::Display for UnknownZone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown time zone: {:?}", self.0)
    }
}

impl std::error::Error for UnknownZone {}

impl fmt::Debug for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Zone({:?})", self.0.iana_name())
    }
}

impl Zone {
    /// The zone's offset from UTC, in seconds, at a time in milliseconds since the epoch.
    pub fn offset(&self, at: i64) -> i32 {
        /// The 400 years after which the calendar repeats, weekdays included, and with it the rule a zone follows.
        const CYCLE: i64 = 146_097 * 86_400_000;
        let (first, last) = (Timestamp::MIN.as_millisecond(), Timestamp::MAX.as_millisecond());
        let bounded = if at > last { last - (last - at).rem_euclid(CYCLE) } else { at.max(first) };
        Timestamp::from_millisecond(bounded).map_or(0, |at| self.0.to_offset(at).seconds())
    }

    /// The zone's own date and time at a time, as the milliseconds a UTC clock showing the same would be at.
    pub fn local(&self, at: i64) -> i64 {
        at + i64::from(self.offset(at)) * 1000
    }
}

/// Every name ICU takes, lowered, with the zone ICU reads for it.
static NAMES: LazyLock<HashMap<String, String>> = LazyLock::new(|| {
    let pairs: Vec<(String, String)> =
        jsjson::decode(include_bytes!("../data/zones.json")).expect("zones.json is a list of pairs of names");
    pairs.into_iter().map(|(name, canonical)| (name.to_ascii_lowercase(), canonical)).collect()
});

static LOADED: LazyLock<Mutex<HashMap<String, Zone>>> = LazyLock::new(Mutex::default);

/// Whether a zone name is one [`load`] takes.
pub fn valid(name: &str) -> bool {
    NAMES.contains_key(&name.to_ascii_lowercase())
}

/// Answers the named zone, read once: a name ICU takes, in any ASCII letter case, read from the database under its
/// own name when the database holds it and otherwise as the zone ICU reads for it. Every other name is refused, the
/// host's "Local" and the empty name included.
pub fn load(name: &str) -> Result<Zone, UnknownZone> {
    let key = name.to_ascii_lowercase();
    if let Some(zone) = LOADED.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
        return Ok(zone.clone());
    }
    let unknown = || UnknownZone(name.to_owned());
    let canonical = NAMES.get(&key).ok_or_else(unknown)?;
    let zone = if canonical == "UTC" {
        TimeZone::UTC
    } else {
        let (name, data) = jiff_tzdb::get(name).or_else(|| jiff_tzdb::get(canonical)).ok_or_else(unknown)?;
        TimeZone::tzif(name, data).map_err(|_| unknown())?
    };
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    Ok(loaded.entry(key).or_insert_with(|| Zone(Arc::new(zone))).clone())
}
