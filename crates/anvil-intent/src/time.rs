use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{IntentError, Result};

/// Lightweight UTC timestamp backed directly by `std::time::SystemTime` and RFC3339 formatting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    secs: i64,
    nanos: u32,
}

impl Timestamp {
    /// Returns the current UTC wall-clock timestamp.
    pub fn now() -> Self {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => Self {
                secs: d.as_secs() as i64,
                nanos: d.subsec_nanos(),
            },
            Err(e) => {
                let d = e.duration();
                let mut secs = -(d.as_secs() as i64);
                let sub = d.subsec_nanos();
                let nanos = if sub == 0 {
                    0
                } else {
                    secs -= 1;
                    1_000_000_000 - sub
                };
                Self { secs, nanos }
            }
        }
    }

    /// Returns a timestamp offset by `delta` whole seconds.
    pub fn add_secs(self, delta: i64) -> Self {
        Self {
            secs: self.secs.saturating_add(delta),
            nanos: self.nanos,
        }
    }

    /// Returns truncated whole seconds elapsed from `earlier` to `self`.
    pub fn num_seconds_since(self, earlier: Self) -> i64 {
        let mut diff = self.secs.saturating_sub(earlier.secs);
        if diff > 0 && self.nanos < earlier.nanos {
            diff -= 1;
        } else if diff < 0 && self.nanos > earlier.nanos {
            diff += 1;
        }
        diff
    }

    /// Formats `self` as UTC `HH:MM:SS` for compact UI activity logs.
    pub fn format_hms(self) -> String {
        let day_secs = self.secs.rem_euclid(86_400);
        let hh = day_secs / 3_600;
        let mm = (day_secs % 3_600) / 60;
        let ss = day_secs % 60;
        format!("{hh:02}:{mm:02}:{ss:02}")
    }

    /// Formats `self` as fixed-width microsecond UTC RFC3339 (`YYYY-MM-DDTHH:MM:SS.ffffffZ`).
    pub fn to_rfc3339(self) -> String {
        let days = self.secs.div_euclid(86_400);
        let day_secs = self.secs.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        let hh = day_secs / 3_600;
        let mm = (day_secs % 3_600) / 60;
        let ss = day_secs % 60;
        let micros = self.nanos / 1_000;
        format!("{year:04}-{month:02}-{day:02}T{hh:02}:{mm:02}:{ss:02}.{micros:06}Z")
    }

    /// Parses an RFC3339 timestamp with `Z` or explicit `±HH:MM` UTC offset.
    pub fn parse_rfc3339(input: &str) -> Result<Self> {
        let s = input.trim();
        let b = s.as_bytes();
        if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
            return Err(IntentError::InvalidInput(format!(
                "invalid RFC3339 timestamp '{s}'"
            )));
        }
        if b[13] != b':' || b[16] != b':' {
            return Err(IntentError::InvalidInput(format!(
                "invalid RFC3339 time separator in '{s}'"
            )));
        }

        let year = parse_u32(&s[0..4])? as i64;
        let month = parse_u32(&s[5..7])?;
        let day = parse_u32(&s[8..10])?;
        let hour = parse_u32(&s[11..13])?;
        let minute = parse_u32(&s[14..16])?;
        let second = parse_u32(&s[17..19])?;

        if !(1..=12).contains(&month)
            || day < 1
            || day > days_in_month(year, month)
            || hour > 23
            || minute > 59
            || second > 60
        {
            return Err(IntentError::InvalidInput(format!(
                "out-of-range RFC3339 date/time '{s}'"
            )));
        }

        let mut rest = &s[19..];
        let mut nanos = 0u32;
        if let Some(after_dot) = rest.strip_prefix('.') {
            let digits_end = after_dot
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(after_dot.len());
            if digits_end == 0 {
                return Err(IntentError::InvalidInput(format!(
                    "empty RFC3339 fractional seconds in '{s}'"
                )));
            }
            let frac = &after_dot[..digits_end];
            let mut scale = 100_000_000u32;
            for ch in frac.bytes().take(9) {
                nanos += u32::from(ch - b'0') * scale;
                scale /= 10;
            }
            rest = &after_dot[digits_end..];
        }

        let tz_offset_secs: i64 = match rest {
            "Z" | "z" => 0,
            _ if rest.len() == 6 && matches!(rest.as_bytes()[0], b'+' | b'-') => {
                if rest.as_bytes()[3] != b':' {
                    return Err(IntentError::InvalidInput(format!(
                        "invalid RFC3339 offset '{rest}' in '{s}'"
                    )));
                }
                let tz_h = parse_u32(&rest[1..3])? as i64;
                let tz_m = parse_u32(&rest[4..6])? as i64;
                if tz_h > 23 || tz_m > 59 {
                    return Err(IntentError::InvalidInput(format!(
                        "out-of-range RFC3339 offset '{rest}' in '{s}'"
                    )));
                }
                let mag = tz_h * 3_600 + tz_m * 60;
                if rest.starts_with('-') { -mag } else { mag }
            }
            _ => {
                return Err(IntentError::InvalidInput(format!(
                    "missing or invalid RFC3339 timezone in '{s}'"
                )));
            }
        };

        let clamped_sec = second.min(59) as i64;
        let days = days_from_civil(year, month, day);
        let local_secs =
            days * 86_400 + i64::from(hour) * 3_600 + i64::from(minute) * 60 + clamped_sec;
        Ok(Self {
            secs: local_secs - tz_offset_secs,
            nanos,
        })
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rfc3339())
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_rfc3339())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse_rfc3339(&raw).map_err(serde::de::Error::custom)
    }
}

fn parse_u32(s: &str) -> Result<u32> {
    s.parse::<u32>().map_err(|_| {
        IntentError::InvalidInput(format!(
            "invalid numeric component '{s}' in RFC3339 timestamp"
        ))
    })
}

fn is_leap_year(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(y) => 29,
        2 => 28,
        _ => 0,
    }
}

// Howard Hinnant's civil/Unix-day conversions over proleptic Gregorian dates.
fn days_from_civil(mut y: i64, m: u32, d: u32) -> i64 {
    if m <= 2 {
        y -= 1;
    }
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m_adj = i64::from(m) + if m > 2 { -3 } else { 9 };
    let doy = (153 * m_adj + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (mp + if mp < 10 { 3 } else { -9 }) as u32;
    if m <= 2 {
        y += 1;
    }
    (y, m, d)
}
