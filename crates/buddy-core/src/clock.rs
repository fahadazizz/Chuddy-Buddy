//! Local time as Buddy writes and says it. Pure: the offset comes from the
//! system (buddy_win::clock), so this is tested on fixed instants.

/// An instant and the UTC offset in force at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalTime {
    /// Milliseconds since 1970-01-01T00:00:00Z.
    pub unix_ms: i64,
    /// Local time minus UTC, in minutes (e.g. +300 for UTC+05:00).
    pub offset_minutes: i32,
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

/// Days since 1970-01-01 → (year, month 1-12, day 1-31), proleptic Gregorian
/// (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// The local calendar fields.
struct Fields {
    year: i64,
    month: u32,
    day: u32,
    weekday: usize,
    hour: i64,
    minute: i64,
    second: i64,
    ms: i64,
}

impl LocalTime {
    fn fields(&self) -> Fields {
        let local = self.unix_ms + i64::from(self.offset_minutes) * 60_000;
        let days = local.div_euclid(86_400_000);
        let in_day = local.rem_euclid(86_400_000);
        let (year, month, day) = civil(days);
        Fields {
            year,
            month,
            day,
            // 1970-01-01 was a Thursday.
            weekday: (days + 4).rem_euclid(7) as usize,
            hour: in_day / 3_600_000,
            minute: in_day / 60_000 % 60,
            second: in_day / 1000 % 60,
            ms: in_day % 1000,
        }
    }

    /// "+05:00", "-03:30", "+00:00".
    pub fn offset(&self) -> String {
        let sign = if self.offset_minutes < 0 { '-' } else { '+' };
        let m = self.offset_minutes.unsigned_abs();
        format!("{sign}{:02}:{:02}", m / 60, m % 60)
    }

    /// RFC 3339 with milliseconds: "2026-12-24T15:04:05.123+05:00".
    pub fn rfc3339(&self) -> String {
        let f = self.fields();
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{}",
            f.year,
            f.month,
            f.day,
            f.hour,
            f.minute,
            f.second,
            f.ms,
            self.offset()
        )
    }

    /// The local date: "2026-12-24".
    pub fn date(&self) -> String {
        let f = self.fields();
        format!("{:04}-{:02}-{:02}", f.year, f.month, f.day)
    }

    /// As said: "Thursday 24 December 2026, 15:04".
    pub fn spoken(&self) -> String {
        let f = self.fields();
        format!(
            "{} {} {} {}, {:02}:{:02}",
            DAYS[f.weekday],
            f.day,
            MONTHS[f.month as usize - 1],
            f.year,
            f.hour,
            f.minute
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instants_are_written_in_local_time_with_their_offset() {
        // 2026-12-24T10:04:05.123Z
        let utc = 1_798_106_645_123;
        let pk = LocalTime {
            unix_ms: utc,
            offset_minutes: 300,
        };
        assert_eq!(pk.rfc3339(), "2026-12-24T15:04:05.123+05:00");
        assert_eq!(pk.date(), "2026-12-24");
        assert_eq!(pk.spoken(), "Thursday 24 December 2026, 15:04");
        // West of UTC, across midnight back into the day before.
        let nf = LocalTime {
            unix_ms: utc - 10 * 3_600_000,
            offset_minutes: -210,
        };
        assert_eq!(nf.rfc3339(), "2026-12-23T20:34:05.123-03:30");
        assert_eq!(nf.spoken(), "Wednesday 23 December 2026, 20:34");
        let z = LocalTime {
            unix_ms: 0,
            offset_minutes: 0,
        };
        assert_eq!(z.rfc3339(), "1970-01-01T00:00:00.000+00:00");
        assert_eq!(z.spoken(), "Thursday 1 January 1970, 00:00");
    }

    #[test]
    fn leap_days_and_year_ends_come_out_right() {
        let at = |y_ms: i64| LocalTime {
            unix_ms: y_ms,
            offset_minutes: 0,
        };
        // 2024-02-29T12:00:00Z, 2100-03-01T00:00:00Z (2100 is not a leap year),
        // 2000-02-29T00:00:00Z (2000 is).
        assert_eq!(at(1_709_208_000_000).date(), "2024-02-29");
        assert_eq!(at(4_107_542_400_000).date(), "2100-03-01");
        assert_eq!(at(951_782_400_000).date(), "2000-02-29");
        // A minute before and at midnight of a new year, UTC+14.
        let kiribati = LocalTime {
            unix_ms: 1_798_711_200_000 - 60_000, // 2026-12-31T10:00Z - 1 min
            offset_minutes: 840,
        };
        assert_eq!(kiribati.rfc3339(), "2026-12-31T23:59:00.000+14:00");
        let next = LocalTime {
            unix_ms: 1_798_711_200_000,
            offset_minutes: 840,
        };
        assert_eq!(next.date(), "2027-01-01");
        assert_eq!(next.spoken(), "Friday 1 January 2027, 00:00");
    }
}
