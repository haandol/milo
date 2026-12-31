/// A date and a time of day without a zone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Civil {
    pub year: i64,
    /// 1 to 12.
    pub month: u32,
    /// 1 to 31.
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub millis: u32,
    /// 0 is Sunday.
    pub weekday: u32,
}

const DAY: i64 = 86_400_000;

/// The days from 1970-01-01 to a date of the proleptic Gregorian calendar.
fn days(year: i64, month: i64, day: i64) -> i64 {
    // Months out of range move the year, as Date.UTC has it.
    let (year, month) = (year + (month - 1).div_euclid(12), (month - 1).rem_euclid(12) + 1);
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year + day - 1 - 719_468
}

/// The milliseconds since the epoch of a UTC date and time. A part out of its range carries into the next, as
/// `Date.UTC` does: day 31 of April is 1 May and month 13 the next January.
pub fn utc_millis(year: i64, month: i64, day: i64, hour: i64, minute: i64, second: i64, millis: i64) -> i64 {
    (((days(year, month, day) * 24 + hour) * 60 + minute) * 60 + second) * 1000 + millis
}

/// The UTC date and time of milliseconds since the epoch.
pub fn civil(millis: i64) -> Civil {
    let (day, time) = (millis.div_euclid(DAY), millis.rem_euclid(DAY));
    let shifted = day + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    Civil {
        year: year_of_era + era * 400 + i64::from(month <= 2),
        month: month as u32,
        day: (of_year - (153 * shifted_month + 2) / 5 + 1) as u32,
        hour: (time / 3_600_000) as u32,
        minute: (time / 60_000 % 60) as u32,
        second: (time / 1000 % 60) as u32,
        millis: (time % 1000) as u32,
        weekday: (day + 4).rem_euclid(7) as u32,
    }
}

/// Formats milliseconds since the epoch as JavaScript's `Date#toISOString` does, with a sign and six digits for a
/// year outside 0 to 9999.
pub fn iso_string(millis: f64) -> String {
    let at = civil(millis as i64);
    let year = match at.year {
        0..=9999 => format!("{:04}", at.year),
        ..0 => format!("-{:06}", -at.year),
        _ => format!("+{:06}", at.year),
    };
    format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.month, at.day, at.hour, at.minute, at.second, at.millis
    )
}

/// Reads a time as V8's `Date.parse` does on a UTC host for the ISO format (a date-only form and a date-time without
/// an offset are UTC, a day up to 31 rolls over past its month's end, a space may stand for the T and an offset may
/// omit its colon) and the HTTP date forms, answering milliseconds since the epoch, or NaN for a text it cannot
/// read.
pub fn date_parse(text: &str) -> f64 {
    let text = text.as_bytes();
    match iso(text) {
        Some(answer) => answer,
        None => http(text).map_or(f64::NAN, |millis| millis as f64),
    }
}

/// A reader of the text that consumes what matches and stays put otherwise.
#[derive(Clone, Copy)]
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn eat(&mut self, byte: u8) -> bool {
        let found = self.0.first() == Some(&byte);
        if found {
            self.0 = &self.0[1..];
        }
        found
    }

    fn digits(&mut self, count: usize) -> Option<i64> {
        let digits = self.0.get(..count).filter(|digits| digits.iter().all(u8::is_ascii_digit))?;
        self.0 = &self.0[count..];
        Some(digits.iter().fold(0, |number, digit| number * 10 + i64::from(digit - b'0')))
    }

    /// One or two digits.
    fn number(&mut self) -> Option<i64> {
        self.digits(2).or_else(|| self.digits(1))
    }

    /// Every digit from here, at least one.
    fn run(&mut self) -> Option<&'a [u8]> {
        let count = self.0.iter().take_while(|byte| byte.is_ascii_digit()).count();
        let (digits, rest) = self.0.split_at(count);
        self.0 = rest;
        (count > 0).then_some(digits)
    }
}

/// The milliseconds of a fraction's digits.
fn fraction(digits: &[u8]) -> i64 {
    (0..3).fold(0, |millis, at| millis * 10 + digits.get(at).map_or(0, |digit| i64::from(digit - b'0')))
}

/// Reads the ISO forms; None when the text has none of them, NaN when one states no time.
fn iso(text: &[u8]) -> Option<f64> {
    let mut read = Reader(text);
    let signed = matches!(text.first(), Some(b'+' | b'-'));
    let year = if signed {
        read.0 = &text[1..];
        read.digits(6)?
    } else {
        read.digits(4)?
    };
    let (mut month, mut day) = (1, 1);
    if read.eat(b'-') {
        month = read.digits(2)?;
        if read.eat(b'-') {
            day = read.digits(2)?;
        }
    }
    let (mut hour, mut minute, mut second, mut millis, mut offset) = (0, 0, 0, 0, Some(0));
    if read.eat(b'T') || read.eat(b' ') {
        hour = read.digits(2)?;
        if !read.eat(b':') {
            return None;
        }
        minute = read.digits(2)?;
        if read.eat(b':') {
            second = read.digits(2)?;
            if read.eat(b'.') {
                millis = fraction(read.run()?);
            }
        }
        if !read.eat(b'Z') {
            let sign = match read.0.first() {
                Some(b'+') => 1,
                Some(b'-') => -1,
                _ => 0,
            };
            if sign != 0 {
                read.0 = &read.0[1..];
                let hours = read.digits(2)?;
                read.eat(b':');
                let minutes = read.digits(2)?;
                offset = (hours <= 23 && minutes <= 59).then_some(sign * (hours * 60 + minutes));
            }
        }
    }
    if !read.0.is_empty() {
        return None;
    }
    let stated = (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour <= 24
        && minute <= 59
        && second <= 59
        && (hour != 24 || (minute, second, millis) == (0, 0, 0))
        && !(text[0] == b'-' && year == 0);
    let Some(offset) = offset.filter(|_| stated) else { return Some(f64::NAN) };
    let year = if text[0] == b'-' { -year } else { year };
    let at = (utc_millis(year, month, day, hour, minute, second, millis) - offset * 60_000) as f64;
    Some(if at.abs() > 8.64e15 { f64::NAN } else { at })
}

const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

impl Reader<'_> {
    /// Consumes one of the names whatever its letters' case and answers its place.
    fn name<'n>(&mut self, names: impl IntoIterator<Item = &'n str>) -> Option<usize> {
        let place = names.into_iter().position(|name| {
            let found = self.0.get(..name.len()).is_some_and(|text| text.eq_ignore_ascii_case(name.as_bytes()));
            if found {
                self.0 = &self.0[name.len()..];
            }
            found
        })?;
        Some(place)
    }

    fn short_day(&mut self) -> Option<usize> {
        self.name(DAYS.map(|day| &day[..3]))
    }

    /// Consumes any run of spaces, which must be there unless the text ends.
    fn spaces(&mut self) -> Option<()> {
        if self.0.first().is_some_and(|byte| *byte != b' ') {
            return None;
        }
        while self.eat(b' ') {}
        Some(())
    }

    fn expect(&mut self, byte: u8) -> Option<()> {
        self.eat(byte).then_some(())
    }

    /// `15:04:05` with an optional fraction of the second, in milliseconds of the day.
    fn clock(&mut self) -> Option<i64> {
        let hour = self.number()?;
        self.expect(b':')?;
        let minute = self.digits(2)?;
        self.expect(b':')?;
        let second = self.digits(2)?;
        let mut millis = 0;
        if self.0.len() >= 2 && matches!(self.0[0], b'.' | b',') && self.0[1].is_ascii_digit() {
            self.0 = &self.0[1..];
            millis = fraction(self.run()?);
        }
        (hour < 24 && minute < 60 && second < 60).then_some(((hour * 60 + minute) * 60 + second) * 1000 + millis)
    }

    /// A zone's abbreviation. Only UTC's is known on a UTC host, and an unknown one is read as UTC.
    fn abbreviation(&mut self) -> Option<()> {
        let text = self.0;
        let signed = |text: &[u8]| {
            let mut read = Reader(text);
            let sign = read.eat(b'+') || read.eat(b'-');
            let hours = sign.then(|| read.run()).flatten()?;
            let value = hours.iter().fold(0u32, |hours, digit| (hours * 10 + u32::from(digit - b'0')).min(100));
            (value <= 23).then_some(1 + hours.len())
        };
        let capitals = text.iter().take(6).take_while(|byte| byte.is_ascii_uppercase()).count();
        let length = if text.starts_with(b"UTC") {
            3
        } else if text.starts_with(b"ChST") || text.starts_with(b"MeST") {
            4
        } else if text.starts_with(b"GMT") {
            3 + signed(&text[3..]).unwrap_or(0)
        } else if text.len() >= 3 && matches!(text[0], b'+' | b'-') {
            signed(text)?
        } else {
            match capitals {
                3 => 3,
                4 if text[3] == b'T' || text.starts_with(b"WITA") => 4,
                5 if text[4] == b'T' => 5,
                _ => return None,
            }
        };
        self.0 = &text[length..];
        Some(())
    }
}

fn days_in(year: i64, month: i64) -> i64 {
    days(year, month + 1, 1) - days(year, month, 1)
}

/// Reads the forms an HTTP date takes: RFC 1123 with a zone's name or offset, RFC 850 and C's asctime, and an
/// RFC 3339 time whose hour is one digit or whose fraction follows a comma.
fn http(text: &[u8]) -> Option<i64> {
    let at = |year, month: i64, day, time, rest: Reader<'_>| {
        (rest.0.is_empty() && (1..=days_in(year, month)).contains(&day))
            .then(|| utc_millis(year, month, day, 0, 0, 0, time))
    };
    let rfc1123 = |zone: &dyn Fn(&mut Reader<'_>) -> Option<i64>| {
        let mut read = Reader(text);
        read.short_day()?;
        read.expect(b',')?;
        read.spaces()?;
        let day = read.digits(2)?;
        read.spaces()?;
        let month = read.name(MONTHS)? as i64 + 1;
        read.spaces()?;
        let year = read.digits(4)?;
        read.spaces()?;
        let time = read.clock()?;
        read.spaces()?;
        let offset = zone(&mut read)?;
        at(year, month, day, time - offset * 60_000, read)
    };
    let named = rfc1123(&|read| read.abbreviation().map(|()| 0));
    let numeric = || {
        rfc1123(&|read| {
            let sign = if read.eat(b'+') { 1 } else { read.expect(b'-').map(|()| -1)? };
            let (hours, minutes) = (read.digits(2)?, read.digits(2)?);
            (hours <= 24 && minutes <= 60).then_some(sign * (hours * 60 + minutes))
        })
    };
    let rfc850 = || {
        let mut read = Reader(text);
        read.name(DAYS)?;
        read.expect(b',')?;
        read.spaces()?;
        let day = read.digits(2)?;
        read.expect(b'-')?;
        let month = read.name(MONTHS)? as i64 + 1;
        read.expect(b'-')?;
        let year = read.digits(2)?;
        read.spaces()?;
        let time = read.clock()?;
        read.spaces()?;
        read.abbreviation()?;
        at(year + if year >= 69 { 1900 } else { 2000 }, month, day, time, read)
    };
    let asctime = || {
        let mut read = Reader(text);
        read.short_day()?;
        read.spaces()?;
        let month = read.name(MONTHS)? as i64 + 1;
        read.spaces()?;
        let day = read.number()?;
        read.spaces()?;
        let time = read.clock()?;
        read.spaces()?;
        at(read.digits(4)?, month, day, time, read)
    };
    let rfc3339 = || {
        let mut read = Reader(text);
        let year = read.digits(4)?;
        read.expect(b'-')?;
        let month = read.digits(2)?;
        read.expect(b'-')?;
        let day = read.digits(2)?;
        read.expect(b'T')?;
        let time = read.clock()?;
        let mut offset = 0;
        if !read.eat(b'Z') {
            let sign = if read.eat(b'+') { 1 } else { read.expect(b'-').map(|()| -1)? };
            let hours = read.digits(2)?;
            read.expect(b':')?;
            let minutes = read.digits(2)?;
            if hours > 24 || minutes > 60 {
                return None;
            }
            offset = sign * (hours * 60 + minutes);
        }
        (1..=12).contains(&month).then(|| at(year, month, day, time - offset * 60_000, read)).flatten()
    };
    named.or_else(numeric).or_else(rfc850).or_else(asctime).or_else(rfc3339)
}
